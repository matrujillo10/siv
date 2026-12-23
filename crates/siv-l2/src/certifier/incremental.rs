//! Incremental-determinism check for `per_file` extractors: scratch copy of the fixtures, real
//! single-file edits, scope snapshots and their diffs.

use crate::error::{L2Error, Result};
use siv_ir::manifest::ExtractorRuntimeConfig;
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

/// Facts of a store grouped by extractor scope (`per_file`: the input file). Every record is a
/// canonical JSON string holding *all* its fields (ids, types, attributes, source file, line),
/// so equality is byte equality of the full record, not just of ids and types.
pub(super) type ScopeSnapshot = BTreeMap<String, Vec<String>>;

pub(super) fn snapshot_store(store: &FactStore) -> Result<ScopeSnapshot> {
    let mut by_scope: ScopeSnapshot = BTreeMap::new();
    for e in store.load_all_entities()? {
        let rec = serde_json::json!([
            "entity",
            e.extractor_id,
            e.id,
            e.fact_type,
            e.attrs,
            e.source_file,
            e.line
        ]);
        by_scope
            .entry(e.scope_key)
            .or_default()
            .push(rec.to_string());
    }
    for r in store.load_all_relations()? {
        let rec = serde_json::json!([
            "relation",
            r.extractor_id,
            r.name,
            r.from_id,
            r.to_ids,
            r.source_file,
            r.line
        ]);
        by_scope
            .entry(r.scope_key)
            .or_default()
            .push(rec.to_string());
    }
    for records in by_scope.values_mut() {
        records.sort();
    }
    Ok(by_scope)
}

/// First difference between two snapshots, restricted to `scopes` (all scopes when `None`).
pub(super) fn diff_snapshots(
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
            let only_l = l.iter().find(|x| !r.contains(x));
            let only_r = r.iter().find(|x| !l.contains(x));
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

pub(super) fn copy_dir_all(from: &Path, to: &Path) -> Result<()> {
    let io = |path: &Path, source| L2Error::Io {
        path: path.to_path_buf(),
        source,
    };
    fs::create_dir_all(to).map_err(|e| io(to, e))?;
    for entry in fs::read_dir(from).map_err(|e| io(from, e))? {
        let entry = entry.map_err(|e| io(from, e))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if src.is_dir() {
            copy_dir_all(&src, &dst)?;
        } else {
            fs::copy(&src, &dst).map_err(|e| io(&src, e))?;
        }
    }
    Ok(())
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

/// Incremental determinism of a `per_file` extractor (ADR-007), on a scratch copy of the
/// fixture with the most input files:
///
/// 1. two clean (`--no-cache`) extractions of identical input yield identical *full* records;
/// 2. a cached cold run equals the clean run, and an immediately repeated cached run re-extracts
///    nothing and changes nothing;
/// 3. for up to [`MAX_INCREMENTAL_MODIFICATIONS`] input files (first, middle, last): modify only
///    that file, re-extract incrementally, and require (a) exactly that scope to be re-extracted,
///    (b) the incremental store to equal a clean extraction of the modified input, and
///    (c) the records of every unmodified file to be byte-identical to the unmodified run. The
///    modified file's own records are allowed to differ.
///
/// Extraction failures on the scratch copy are reported as a failed check.
pub(super) fn run_incremental_determinism_check(
    ext_root: &Path,
    manifest: &siv_ir::manifest::ExtractorManifest,
    fixture_inputs: &[super::extractor::FixtureInput],
) -> Result<IncrementalOutcome> {
    let patterns = &manifest.extractor.file_patterns;
    // Prefer the fixture exercising the most files (ties: first, i.e. smallest declared)
    let Some(first_input) = fixture_inputs.first() else {
        return Ok(IncrementalOutcome {
            passed: false,
            detail: "no fixture input to run the incremental determinism check on".to_string(),
        });
    };
    let mut best = first_input;
    let mut best_count = extractor_input_files(&first_input.dir, patterns).len();
    for d in &fixture_inputs[1..] {
        let n = extractor_input_files(&d.dir, patterns).len();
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
    if best_count == 0 {
        return fail(format!(
            "fixture input '{}' has no file matching file_patterns {patterns:?}: nothing to modify",
            best.display()
        ));
    }

    let rt = ExtractorRuntimeConfig {
        targets: vec![".".to_string()],
        trusted: true,
        options: options.clone(),
        ..Default::default()
    };
    let extract = |root: &Path, store: &mut FactStore, no_cache: bool| {
        run_cli_extractor(ext_root, manifest, &rt, root, store, no_cache)
    };
    let clean_snapshot = |root: &Path| -> Result<ScopeSnapshot> {
        let mut store = FactStore::open_in_memory()?;
        extract(root, &mut store, true)?;
        snapshot_store(&store)
    };

    let base = ScratchDir::new()?;
    copy_dir_all(best, &base.0)?;
    let files = extractor_input_files(&base.0, patterns);

    // 1. Repeatability of clean extraction on identical input
    let (first, second) = match (clean_snapshot(&base.0), clean_snapshot(&base.0)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return fail(format!("extraction failed: {e}")),
    };
    if let Some(d) = diff_snapshots(&first, &second, None) {
        return fail(format!(
            "two clean extractions of identical input differ: {d}"
        ));
    }

    // 2. Cached cold run == clean run; repeated cached run re-extracts nothing
    {
        let mut store = FactStore::open_in_memory()?;
        let outcome = (|| -> Result<Option<String>> {
            extract(&base.0, &mut store, false)?;
            if let Some(d) = diff_snapshots(&first, &snapshot_store(&store)?, None) {
                return Ok(Some(format!("cached cold run differs from clean run: {d}")));
            }
            let rerun = extract(&base.0, &mut store, false)?;
            if rerun.scopes_extracted != 0 {
                return Ok(Some(format!(
                    "unchanged input was re-extracted ({} scope(s)) instead of served from cache",
                    rerun.scopes_extracted
                )));
            }
            if let Some(d) = diff_snapshots(&first, &snapshot_store(&store)?, None) {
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

    // 3. Modify one file at a time, re-extract incrementally, compare with a clean extraction
    let mut picks: Vec<usize> = vec![0, files.len() / 2, files.len() - 1];
    picks.dedup();
    picks.sort_unstable();
    picks.dedup();
    picks.truncate(MAX_INCREMENTAL_MODIFICATIONS);
    for idx in &picks {
        let changed = &files[*idx];
        let work = ScratchDir::new()?;
        copy_dir_all(&base.0, &work.0)?;
        let mut store = FactStore::open_in_memory()?;
        if let Err(e) = extract(&work.0, &mut store, false) {
            return fail(format!("extraction failed: {e}"));
        }

        // A harmless edit: one extra trailing newline (the file's content hash changes).
        let target = work.0.join(changed);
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
        let incremental = snapshot_store(&store)?;
        let clean = match clean_snapshot(&work.0) {
            Ok(c) => c,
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
            "{} input file(s); clean runs repeatable; cached rerun re-extracted nothing; {} single-file edit(s) re-extracted exactly one scope, matched a clean extraction, and left unmodified files' full records byte-identical",
            files.len(),
            picks.len()
        ),
    })
}
