use crate::error::{PkgError, Result};
use crate::loader::{LoadedPreset, read_siv};
use siv_ir::Span;
use siv_ir::ast::{
    BinderDecl, BinderItem, Declaration, Expr, OverrideItem, SivFile, UnclassifiedPolicy,
};
use siv_ir::ir::{
    AppliedExclusion, ResolvedBinder, ResolvedBinding, ResolvedRelationBinding,
    ResolvedUnclassified,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Performs ADR-008 Step 1 (Strict Binder Flattening):
/// - Expands preset & local/glob sub-binder imports while rejecting import cycles.
///   Relative local imports resolve against the directory of the importing `.siv` file
///   (not the project root); absolute paths are rejected, and preset binders may only import
///   other presets.
/// - Flattens every binder file / preset exactly once, so diamond imports (A -> B, A -> C,
///   B -> D, C -> D) contribute D's bindings a single time.
/// - Rejects conflicting bindings or unclassified policies without explicit `override`.
/// - Applies `override <qualified_name> { exclude where ... because ... }` strictly.
pub fn flatten_binder(
    project_root: &Path,
    root_path: &Path,
    root_binder: &BinderDecl,
    presets: &BTreeMap<String, LoadedPreset>,
) -> Result<(ResolvedBinder, Vec<SivFile>)> {
    flatten_binder_in(project_root, root_path, root_binder, presets, None)
}

pub(crate) fn flatten_binder_in(
    project_root: &Path,
    root_path: &Path,
    root_binder: &BinderDecl,
    presets: &BTreeMap<String, LoadedPreset>,
    snapshot: Option<&Path>,
) -> Result<(ResolvedBinder, Vec<SivFile>)> {
    let mut state = FlattenState {
        snapshot,
        project_root,
        presets,
        stack: Vec::new(),
        done: HashSet::new(),
        bindings: Vec::new(),
        named_index: HashMap::new(),
        selector_index: HashMap::new(),
        relation_bindings: Vec::new(),
        unclassified: BTreeMap::new(),
        pending_overrides: Vec::new(),
        loaded_sub_files: Vec::new(),
    };

    let root_id = canonical_id(root_path);
    let root_label = display_label(project_root, root_path);
    state.begin_unit(&root_id, &root_label)?;
    state.visit_binder(root_binder, &Importer::File(root_path.to_path_buf()))?;
    state.finish_unit(&root_id);

    // Apply all collected overrides strictly against named bindings
    for ov in state.pending_overrides {
        let target_key = ov.target.as_dotted();
        let Some(&idx) = state.named_index.get(&target_key) else {
            return Err(PkgError::UnknownOverrideTarget {
                target: target_key,
                span: ov.span,
            });
        };
        state.bindings[idx].exclusions.push(AppliedExclusion {
            exclude_where: ov.exclude_where,
            because: ov.because,
            defined_in: ov.span,
        });
    }

    let resolved = ResolvedBinder {
        name: root_binder.name.clone(),
        bindings: state.bindings,
        relation_bindings: state.relation_bindings,
        unclassified_policies: state.unclassified.into_values().collect(),
    };

    Ok((resolved, state.loaded_sub_files))
}

/// The binder unit whose `import` items are being expanded.
enum Importer {
    /// A `.siv` file on disk; its directory is the base for relative imports.
    File(PathBuf),
    /// A preset package binder, identified by its `deps.toml` key.
    Preset(String),
}

struct FlattenState<'a> {
    snapshot: Option<&'a Path>,
    project_root: &'a Path,
    presets: &'a BTreeMap<String, LoadedPreset>,
    /// Import chain currently being flattened as `(canonical id, display label)`.
    /// The unit of cycle detection and dedup is the whole file (all of its `binder`
    /// declarations) or the whole preset, never a single `binder` declaration.
    stack: Vec<(String, String)>,
    /// Units already fully flattened; re-importing one (diamond) is a no-op.
    done: HashSet<String>,
    bindings: Vec<ResolvedBinding>,
    named_index: HashMap<String, usize>,
    /// Keyed by `(source_type, filter_json)` to catch ambiguous duplicate bindings.
    selector_index: HashMap<(String, String), Span>,
    relation_bindings: Vec<ResolvedRelationBinding>,
    unclassified: BTreeMap<String, ResolvedUnclassified>,
    pending_overrides: Vec<OverrideItem>,
    loaded_sub_files: Vec<SivFile>,
}

impl<'a> FlattenState<'a> {
    /// Marks `id` as being flattened. Returns `Ok(false)` when it was already flattened
    /// (diamond import), and `ImportCycle` when it is still on the import chain.
    fn begin_unit(&mut self, id: &str, label: &str) -> Result<bool> {
        if let Some(pos) = self.stack.iter().position(|(sid, _)| sid == id) {
            let mut chain: Vec<&str> = self.stack[pos..].iter().map(|(_, l)| l.as_str()).collect();
            chain.push(label);
            return Err(PkgError::ImportCycle {
                cycle: chain.join(" -> "),
            });
        }
        if self.done.contains(id) {
            return Ok(false);
        }
        self.stack.push((id.to_string(), label.to_string()));
        Ok(true)
    }

    fn finish_unit(&mut self, id: &str) {
        self.stack.pop();
        self.done.insert(id.to_string());
    }

    fn visit_binder(&mut self, binder: &BinderDecl, importer: &Importer) -> Result<()> {
        for item in &binder.items {
            match item {
                BinderItem::Import(imp) => {
                    if imp.is_preset {
                        let key = imp.target.split('@').next().unwrap_or(&imp.target);
                        let preset =
                            self.presets
                                .get(key)
                                .ok_or_else(|| PkgError::UnknownPreset {
                                    name: imp.target.clone(),
                                    span: imp.span.clone(),
                                })?;
                        let pid = format!("preset:{key}");
                        if self.begin_unit(&pid, &pid)? {
                            let preset_binder = preset.binder.clone();
                            self.visit_binder(&preset_binder, &Importer::Preset(key.to_string()))?;
                            self.finish_unit(&pid);
                        }
                    } else {
                        let importing_file = match importer {
                            Importer::File(path) => path,
                            Importer::Preset(name) => {
                                return Err(PkgError::PresetLocalImport {
                                    preset: name.clone(),
                                    pattern: imp.target.clone(),
                                    span: imp.span.clone(),
                                });
                            }
                        };
                        let paths =
                            self.expand_local_import(importing_file, &imp.target, &imp.span)?;
                        for path in paths {
                            let sub_id = canonical_id(&path);
                            let label = display_label(self.project_root, &path);
                            if !self.begin_unit(&sub_id, &label)? {
                                continue;
                            }
                            let file = read_siv(&path)?;
                            let sub_binders: Vec<BinderDecl> = file
                                .declarations
                                .iter()
                                .filter_map(|d| match d {
                                    Declaration::Binder(b) => Some(b.clone()),
                                    _ => None,
                                })
                                .collect();
                            self.loaded_sub_files.push(file);
                            let sub_importer = Importer::File(path);
                            for sb in &sub_binders {
                                self.visit_binder(sb, &sub_importer)?;
                            }
                            self.finish_unit(&sub_id);
                        }
                    }
                }
                BinderItem::Override(ov) => {
                    self.pending_overrides.push(ov.clone());
                }
                BinderItem::Bind(b) => {
                    let qualified_name =
                        b.label.as_ref().map(|lbl| format!("{}.{lbl}", binder.name));
                    let source_type = b.source_type.as_dotted();
                    let filter_key = b
                        .filter
                        .as_ref()
                        .map(Expr::structural_key)
                        .unwrap_or_default();

                    if let Some(ref qname) = qualified_name
                        && let Some(&prev_idx) = self.named_index.get(qname)
                    {
                        return Err(PkgError::BinderConflict {
                            message: format!("duplicate named binding '{qname}'"),
                            first: self.bindings[prev_idx].defined_in.clone(),
                            second: b.span.clone(),
                        });
                    }

                    let sel_key = (source_type.clone(), filter_key);
                    if let Some(prev_span) = self.selector_index.get(&sel_key) {
                        return Err(PkgError::BinderConflict {
                            message: format!(
                                "conflicting binding for '{source_type}'. Remove the duplicate or combine distinct targets with `as A, B`. Check references to named bindings before combining"
                            ),
                            first: prev_span.clone(),
                            second: b.span.clone(),
                        });
                    }
                    self.selector_index.insert(sel_key, b.span.clone());

                    let idx = self.bindings.len();
                    if let Some(ref qname) = qualified_name {
                        self.named_index.insert(qname.clone(), idx);
                    }
                    self.bindings.push(ResolvedBinding {
                        qualified_name,
                        source_type,
                        filter: b.filter.clone(),
                        targets: b.targets.iter().map(|t| t.as_dotted()).collect(),
                        exclusions: Vec::new(),
                        defined_in: b.span.clone(),
                    });
                }
                BinderItem::BindRelation(br) => {
                    self.relation_bindings.push(ResolvedRelationBinding {
                        source_relation: br.source_relation.as_dotted(),
                        targets: br.targets.iter().map(|t| t.as_dotted()).collect(),
                        defined_in: br.span.clone(),
                    });
                }
                BinderItem::Unclassified(u) => {
                    let st = u.source_type.as_dotted();
                    if let Some(existing) = self.unclassified.get(&st) {
                        if existing.policy != u.policy {
                            return Err(PkgError::BinderConflict {
                                message: format!(
                                    "conflicting unclassified policy for '{st}' ({} vs {})",
                                    existing.policy, u.policy
                                ),
                                first: existing.defined_in.clone(),
                                second: u.span.clone(),
                            });
                        }
                    } else {
                        self.unclassified.insert(
                            st.clone(),
                            ResolvedUnclassified {
                                source_type: st,
                                policy: u.policy,
                                defined_in: u.span.clone(),
                            },
                        );
                    }
                }
            }
        }

        Ok(())
    }

    /// Expands a local import relative to the directory of `importing_file` (v1 semantics).
    /// A pattern matching nothing is an `EmptyImport` error; when the same pattern would
    /// match relative to the project root (the v0 behavior), the error carries a migration
    /// hint instead of silently falling back.
    fn expand_local_import(
        &self,
        importing_file: &Path,
        pattern: &str,
        span: &Span,
    ) -> Result<Vec<PathBuf>> {
        if Path::new(pattern).has_root() {
            return Err(PkgError::AbsoluteImport {
                pattern: pattern.to_string(),
                span: span.clone(),
            });
        }
        let base_dir = importing_file.parent().unwrap_or_else(|| Path::new(""));
        let files = glob_files(base_dir, pattern)?;
        if let Some(root) = self.snapshot {
            for file in &files {
                let resolved = file.canonicalize().map_err(|source| PkgError::Io {
                    path: file.clone(),
                    source,
                })?;
                if !resolved.starts_with(root) {
                    return Err(PkgError::ImportOutsideSnapshot(file.clone()));
                }
            }
        }
        if !files.is_empty() {
            return Ok(files);
        }
        let hint = self.migration_hint(base_dir, pattern)?;
        Err(PkgError::EmptyImport {
            pattern: pattern.to_string(),
            importing_file: importing_file.to_path_buf(),
            hint,
            span: span.clone(),
        })
    }

    /// If `pattern` resolved against the project root (v0) would match files, explains that
    /// imports now resolve against the importing file and suggests the equivalent pattern.
    fn migration_hint(&self, base_dir: &Path, pattern: &str) -> Result<Option<Box<str>>> {
        if base_dir == self.project_root {
            return Ok(None);
        }
        let legacy = glob_files(self.project_root, pattern)?;
        let Some(first) = legacy.first() else {
            return Ok(None);
        };
        let suggestion = base_dir.strip_prefix(self.project_root).ok().map(|rel| {
            let ups = "../".repeat(rel.components().count());
            format!("{ups}{}", pattern.strip_prefix("./").unwrap_or(pattern))
        });
        let did_you_mean = suggestion
            .map(|s| format!("; did you mean \"{s}\"?"))
            .unwrap_or_default();
        let hint = format!(
            "relative imports resolve against the importing file's directory since v1, but \"{pattern}\" matches {} file(s) relative to the project root (e.g. {}){did_you_mean}",
            legacy.len(),
            first.display(),
        );
        Ok(Some(hint.into_boxed_str()))
    }
}

/// Project-relative path for diagnostics (falls back to the path as given).
fn display_label(project_root: &Path, path: &Path) -> String {
    path.strip_prefix(project_root)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

fn canonical_id(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Expands `.`/`..` path segments, plain file names and `*` path-segment globs
/// (e.g. `../services/*/siv.binder.siv`) below `base_dir`, in deterministic sorted order.
/// Returns the matching files (possibly none).
fn glob_files(base_dir: &Path, pattern: &str) -> Result<Vec<PathBuf>> {
    let mut current = vec![base_dir.to_path_buf()];

    for seg in pattern.split('/').filter(|s| !s.is_empty() && *s != ".") {
        let mut next = Vec::new();
        if seg == ".." {
            next.extend(current.iter().map(|dir| parent_dir(dir)));
        } else if seg.contains('*') {
            for dir in current {
                if !dir.is_dir() {
                    continue;
                }
                let entries = fs::read_dir(&dir).map_err(|source| PkgError::Io {
                    path: dir.clone(),
                    source,
                })?;
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if wildcard_match(seg, &name_str) {
                        next.push(entry.path());
                    }
                }
            }
        } else {
            for dir in current {
                let candidate = dir.join(seg);
                if candidate.exists() {
                    next.push(candidate);
                }
            }
        }
        current = next;
    }

    let mut files: Vec<PathBuf> = current.into_iter().filter(|p| p.is_file()).collect();
    files.sort();
    Ok(files)
}

/// Lexical parent so diagnostics show `project/services/..` rather than `project/siv/../services/..`.
fn parent_dir(dir: &Path) -> PathBuf {
    match dir.components().next_back() {
        Some(Component::Normal(_)) => dir.parent().unwrap_or(dir).to_path_buf(),
        _ => dir.join(".."),
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    if !parts[0].is_empty() {
        if let Some(after) = rest.strip_prefix(parts[0]) {
            rest = after;
        } else {
            return false;
        }
    }
    let last = parts[parts.len() - 1];
    if !last.is_empty() {
        if let Some(before) = rest.strip_suffix(last) {
            rest = before;
        } else {
            return false;
        }
    }
    for mid in &parts[1..parts.len() - 1] {
        if let Some(pos) = rest.find(mid) {
            rest = &rest[pos + mid.len()..];
        } else {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
fn _assert_policy_copy(_p: UnclassifiedPolicy) {}
