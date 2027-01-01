//! Extractor identity determinism across roots and cache states, plus single-file edit
//! checks for incremental extractors.

use crate::error::{L2Error, Result};
use siv_ir::manifest::{CacheScope, ExtractorRuntimeConfig};
use siv_store::{FactStore, run_cli_extractor};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum number of distinct input files the incremental determinism check modifies (first,
/// middle and last in path order), each in its own cycle.
pub(super) const MAX_INCREMENTAL_MODIFICATIONS: usize = 3;

pub(super) struct IncrementalOutcome {
    pub(super) passed: bool,
    pub(super) detail: String,
}

/// Canonical JSON records indexed by the scope that owns them.
type ScopeSnapshot = BTreeMap<String, Vec<String>>;

#[derive(Clone, Copy)]
enum SnapshotKind {
    Full,
    Identity,
}

fn snapshot_store(store: &FactStore, kind: SnapshotKind) -> Result<ScopeSnapshot> {
    let mut by_scope: ScopeSnapshot = BTreeMap::new();
    for e in store.load_all_entities()? {
        let rec = match kind {
            SnapshotKind::Full => serde_json::json!([
                "entity",
                e.extractor_id,
                e.id,
                e.fact_type,
                e.attrs,
                e.source_file,
                e.line
            ]),
            SnapshotKind::Identity => {
                serde_json::json!(["entity", e.extractor_id, e.id, e.fact_type])
            }
        };
        by_scope
            .entry(e.scope_key)
            .or_default()
            .push(rec.to_string());
    }
    for mut r in store.load_all_relations()? {
        let rec = match kind {
            SnapshotKind::Full => serde_json::json!([
                "relation",
                r.extractor_id,
                r.name,
                r.from_id,
                r.to_ids,
                r.source_file,
                r.line
            ]),
            SnapshotKind::Identity => {
                r.to_ids.sort_unstable();
                serde_json::json!(["relation", r.extractor_id, r.name, r.from_id, r.to_ids])
            }
        };
        by_scope
            .entry(r.scope_key)
            .or_default()
            .push(rec.to_string());
    }
    for records in by_scope.values_mut() {
        records.sort_unstable();
    }
    Ok(by_scope)
}

/// First difference between two snapshots, restricted to `scopes` (all scopes when `None`).
fn diff_snapshots(
    left: &ScopeSnapshot,
    right: &ScopeSnapshot,
    scopes: Option<&BTreeSet<&str>>,
) -> Option<String> {
    let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    for key in keys {
        if scopes.is_some_and(|s| !s.contains(key.as_str())) {
            continue;
        }
        let empty = Vec::new();
        let l = left.get(key).unwrap_or(&empty);
        let r = right.get(key).unwrap_or(&empty);
        if l != r {
            let only_l = l.iter().find(|x| r.binary_search(x).is_err());
            let only_r = r.iter().find(|x| l.binary_search(x).is_err());
            return Some(format!(
                "scope '{key}': {} vs {} record(s); first record only in the first run: {}; only in the second: {}",
                l.len(),
                r.len(),
                only_l.map_or("<none>", String::as_str),
                only_r.map_or("<none>", String::as_str),
            ));
        }
    }
    None
}

/// Throw-away directory removed on drop.
pub(super) struct ScratchDir(PathBuf);

impl ScratchDir {
    pub(super) fn new() -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "siv_l2_incremental_{}_{}_{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).map_err(|source| L2Error::Io {
            path: dir.clone(),
            source,
        })?;
        Ok(Self(dir))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir_all(from: &Path, to: &Path, reverse: bool) -> Result<()> {
    let io = |path: &Path, source| L2Error::Io {
        path: path.to_path_buf(),
        source,
    };
    fs::create_dir_all(to).map_err(|e| io(to, e))?;
    let mut entries = fs::read_dir(from)
        .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>())
        .map_err(|e| io(from, e))?;
    entries.sort_unstable_by_key(|entry| entry.file_name());
    if reverse {
        entries.reverse();
    }
    for entry in entries {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|e| io(&src, e))?;
        if kind.is_dir() {
            copy_dir_all(&src, &dst, reverse)?;
        } else if kind.is_symlink() {
            copy_symlink(&src, &dst, kind).map_err(|e| io(&src, e))?;
        } else if kind.is_file() {
            fs::copy(&src, &dst).map_err(|e| io(&src, e))?;
        }
    }
    Ok(())
}

fn copy_symlink(from: &Path, to: &Path, _kind: fs::FileType) -> std::io::Result<()> {
    let target = fs::read_link(from)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
        if _kind.is_symlink_dir() {
            symlink_dir(target, to)
        } else {
            symlink_file(target, to)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, to);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Input files of `dir` the extractor's `file_patterns` select, as sorted `/`-separated paths
/// relative to `dir`. Reuses [`siv_store::walk_target_files`] so symlink loops are not followed
/// and `.gitignore` / skipped-directory semantics match extractor execution.
pub(super) fn extractor_input_files(dir: &Path, patterns: &[String]) -> Vec<String> {
    let Ok(paths) = siv_store::walk_target_files(dir, dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = paths
        .into_iter()
        .filter_map(|p| {
            p.strip_prefix(dir)
                .ok()
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        })
        .filter(|f| siv_store::matches_file_patterns(f, patterns))
        .collect();
    files.sort();
    files
}

/// Checks the fixture exercising the most input files. Identity includes the extractor, owning
/// scope, entity IDs and types, and relation endpoints.
///
/// Both cache scopes must agree across clean roots with reversed fixture creation order, and
/// when a cold cache is populated and then reused. Per-file extractors also undergo the
/// ADR-007 checks for repeatability and exact full-record preservation after single-file edits.
pub(super) fn run_determinism_check(
    ext_root: &Path,
    manifest: &siv_ir::manifest::ExtractorManifest,
    fixture_inputs: &[super::extractor::FixtureInput],
) -> Result<IncrementalOutcome> {
    let per_file = manifest.extractor.cache_scope == CacheScope::PerFile;
    let snapshot_kind = if per_file {
        SnapshotKind::Full
    } else {
        SnapshotKind::Identity
    };
    let patterns = &manifest.extractor.file_patterns;
    // Prefer the fixture exercising the most files (ties: first, i.e. smallest declared)
    let Some(first_input) = fixture_inputs.first() else {
        return Ok(IncrementalOutcome {
            passed: false,
            detail: "no fixture input to run the incremental determinism check on".to_string(),
        });
    };
    let file_count = |dir: &Path| -> Result<usize> {
        if per_file {
            Ok(extractor_input_files(dir, patterns).len())
        } else {
            Ok(siv_store::scope_files_filtered_in_project(dir, dir, patterns)?.len())
        }
    };
    let mut best = first_input;
    let mut best_count = file_count(&first_input.dir)?;
    for d in &fixture_inputs[1..] {
        let n = file_count(&d.dir)?;
        if n > best_count {
            best = d;
            best_count = n;
        }
    }
    // The fixture's own `options.json` applies to every run of its scratch copy.
    let (best, options) = (&best.dir, &best.options);
    let fail = |detail: String| {
        Ok(IncrementalOutcome {
            passed: false,
            detail,
        })
    };
    if per_file && best_count == 0 {
        return fail(format!(
            "fixture input '{}' has no file matching file_patterns {patterns:?}: nothing to modify",
            best.display()
        ));
    }

    let rt = ExtractorRuntimeConfig {
        targets: vec![siv_ir::manifest::ExtractorTarget::optional(".")],
        trusted: true,
        options: options.clone(),
        ..Default::default()
    };
    let extract = |root: &Path, store: &mut FactStore, no_cache: bool| {
        run_cli_extractor(ext_root, manifest, &rt, root, store, no_cache)
    };
    let clean_store = |root: &Path| -> Result<FactStore> {
        let mut store = FactStore::open_in_memory()?;
        extract(root, &mut store, true)?;
        Ok(store)
    };

    let base = ScratchDir::new()?;
    copy_dir_all(best, &base.0, false)?;
    let files = if per_file {
        let files = extractor_input_files(&base.0, patterns);
        if files.is_empty() {
            return fail("scratch copy has no input files to modify".to_string());
        }
        files
    } else {
        Vec::new()
    };
    let base_store = match clean_store(&base.0) {
        Ok(store) => store,
        Err(e) => return fail(format!("extraction failed: {e}")),
    };
    let first = snapshot_store(&base_store, snapshot_kind)?;

    // Keep the existing full-record check for repeated extractions within one per-file root.
    if per_file {
        let repeated = match clean_store(&base.0) {
            Ok(store) => snapshot_store(&store, SnapshotKind::Full)?,
            Err(e) => return fail(format!("extraction failed: {e}")),
        };
        if let Some(d) = diff_snapshots(&first, &repeated, None) {
            return fail(format!(
                "two clean extractions of identical input differ: {d}"
            ));
        }
    }

    let reversed = ScratchDir::new()?;
    copy_dir_all(best, &reversed.0, true)?;
    let other = match clean_store(&reversed.0) {
        Ok(store) => snapshot_store(&store, SnapshotKind::Identity)?,
        Err(e) => return fail(format!("extraction from the reversed fixture failed: {e}")),
    };
    let first_identity = snapshot_store(&base_store, SnapshotKind::Identity)?;
    if let Some(d) = diff_snapshots(&first_identity, &other, None) {
        return fail(format!(
            "identity differs between clean roots with opposite fixture creation orders: {d}"
        ));
    }
    drop(base_store);

    // 2. Cached cold run == clean run; repeated cached run re-extracts nothing
    {
        let mut store = FactStore::open_in_memory()?;
        let outcome = (|| -> Result<Option<String>> {
            extract(&base.0, &mut store, false)?;
            if let Some(d) = diff_snapshots(&first, &snapshot_store(&store, snapshot_kind)?, None) {
                return Ok(Some(format!("cached cold run differs from clean run: {d}")));
            }
            let rerun = extract(&base.0, &mut store, false)?;
            if rerun.scopes_extracted != 0 {
                return Ok(Some(format!(
                    "unchanged input was re-extracted ({} scope(s)) instead of served from cache",
                    rerun.scopes_extracted
                )));
            }
            if let Some(d) = diff_snapshots(&first, &snapshot_store(&store, snapshot_kind)?, None) {
                return Ok(Some(format!("cached rerun changed the records: {d}")));
            }
            Ok(None)
        })();
        match outcome {
            Ok(None) => {}
            Ok(Some(d)) => return fail(d),
            Err(e) => return fail(format!("extraction failed: {e}")),
        }
    }

    let identity_detail = format!(
        "{best_count} input file(s); identities agree across clean roots and opposite fixture creation orders; cached rerun re-extracted nothing"
    );
    if !per_file {
        return Ok(IncrementalOutcome {
            passed: true,
            detail: identity_detail,
        });
    }

    // 3. Modify one file at a time, re-extract incrementally, compare with a clean extraction
    let mut picks: Vec<usize> = vec![0, files.len() / 2, files.len() - 1];
    picks.dedup();
    picks.sort_unstable();
    picks.dedup();
    picks.truncate(MAX_INCREMENTAL_MODIFICATIONS);
    for idx in &picks {
        let changed = &files[*idx];
        let work = ScratchDir::new()?;
        copy_dir_all(&base.0, &work.0, false)?;
        let mut store = FactStore::open_in_memory()?;
        if let Err(e) = extract(&work.0, &mut store, false) {
            return fail(format!("extraction failed: {e}"));
        }

        // A harmless edit: one extra trailing newline (the file's content hash changes).
        let target = work.0.join(changed);
        let canonical_work = work.0.canonicalize().map_err(|source| L2Error::Io {
            path: work.0.clone(),
            source,
        })?;
        let target = target.canonicalize().map_err(|source| L2Error::Io {
            path: target.clone(),
            source,
        })?;
        if !target.starts_with(&canonical_work) {
            return fail(format!(
                "fixture edit '{changed}' resolves outside the scratch copy"
            ));
        }
        let mut bytes = fs::read(&target).map_err(|source| L2Error::Io {
            path: target.clone(),
            source,
        })?;
        bytes.push(b'\n');
        fs::write(&target, bytes).map_err(|source| L2Error::Io {
            path: target.clone(),
            source,
        })?;

        let stats = match extract(&work.0, &mut store, false) {
            Ok(s) => s,
            Err(e) => {
                return fail(format!(
                    "incremental extraction after editing '{changed}' failed: {e}"
                ));
            }
        };
        if stats.scopes_extracted != 1 || stats.cache_hits != files.len() - 1 {
            return fail(format!(
                "editing only '{changed}' re-extracted {} scope(s) with {} cache hit(s) (expected 1 and {})",
                stats.scopes_extracted,
                stats.cache_hits,
                files.len() - 1
            ));
        }
        let incremental = snapshot_store(&store, snapshot_kind)?;
        let clean = match clean_store(&work.0) {
            Ok(store) => snapshot_store(&store, SnapshotKind::Full)?,
            Err(e) => {
                return fail(format!(
                    "clean extraction after editing '{changed}' failed: {e}"
                ));
            }
        };
        if let Some(d) = diff_snapshots(&incremental, &clean, None) {
            return fail(format!(
                "after editing '{changed}', incremental extraction differs from a clean extraction: {d}"
            ));
        }
        let unchanged: BTreeSet<&str> = files
            .iter()
            .filter(|f| *f != changed)
            .map(String::as_str)
            .collect();
        if let Some(d) = diff_snapshots(&first, &incremental, Some(&unchanged)) {
            return fail(format!(
                "after editing '{changed}', records of unmodified files changed: {d}"
            ));
        }
    }

    Ok(IncrementalOutcome {
        passed: true,
        detail: format!(
            "{identity_detail}; clean runs repeatable; {} single-file edit(s) re-extracted exactly one scope, matched a clean extraction, and left unmodified files' full records byte-identical",
            picks.len()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certify_extractor_package;

    #[test]
    fn certification_checks_both_cache_scopes_for_root_dependent_identities() {
        for scope in ["per_target", "per_file"] {
            let scratch = ScratchDir::new().unwrap();
            let pkg = &scratch.0;
            let fixture = pkg.join("l2/fixtures/small");
            let input = fixture.join("input");
            fs::create_dir_all(&input).unwrap();
            fs::write(input.join("a.txt"), "a\n").unwrap();
            fs::write(input.join("b.txt"), "b\n").unwrap();
            fs::write(
                pkg.join("siv.extractor.toml"),
                format!(
                    r#"[package]
name = "demo-extractor"
version = "1.0.0"

[extractor]
dependencies = []
cache_scope = "{scope}"
file_patterns = ["**/*.txt"]
command = ["python3", "extract.py"]
"#
                ),
            )
            .unwrap();
            fs::write(
                pkg.join("extract.py"),
                r#"import json
import sys
from pathlib import Path

payload = json.load(sys.stdin)
root = Path(payload["project_root"])
prefix = root.name if payload["options"]["use_root"] else "input"
for target in payload["targets"]:
    for file in target["files"]:
        path = Path(file)
        print(json.dumps({"kind": "entity", "id": prefix + ":" + path.name,
                          "type": "T.Item", "source_file": path.relative_to(root).as_posix(),
                          "line": 1}))
"#,
            )
            .unwrap();
            fs::write(
                fixture.join("expected.facts.jsonl"),
                concat!(
                    r#"{"kind":"entity","id":"input:a.txt","type":"T.Item","source_file":"a.txt","line":1}"#,
                    "\n",
                    r#"{"kind":"entity","id":"input:b.txt","type":"T.Item","source_file":"b.txt","line":1}"#,
                    "\n",
                ),
            )
            .unwrap();

            fs::write(pkg.join("schema.siv"), "metamodel T { entity Item {} }").unwrap();
            let options = fixture.join("options.json");
            fs::write(&options, r#"{"use_root":false}"#).unwrap();
            let stable = certify_extractor_package(pkg).unwrap();
            assert!(stable.certified, "{scope}: {stable:#?}");
            assert_eq!(stable.incremental_determinism_passed, Some(true));
            let detail = stable.incremental_determinism_detail.unwrap();
            assert!(
                detail.contains("opposite fixture creation orders"),
                "{detail}"
            );
            assert!(
                detail.contains("cached rerun re-extracted nothing"),
                "{detail}"
            );

            fs::write(&options, r#"{"use_root":true}"#).unwrap();
            let unstable = certify_extractor_package(pkg).unwrap();
            assert!(unstable.fixtures[0].passed);
            assert!(!unstable.certified, "{scope}: {unstable:#?}");
            assert_eq!(unstable.incremental_determinism_passed, Some(false));
            let detail = unstable.incremental_determinism_detail.unwrap();
            assert!(
                detail.contains("identity differs between clean roots"),
                "{detail}"
            );
        }
    }
}
