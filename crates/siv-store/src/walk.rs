//! Extractor target discovery: `file_patterns` matching (`globset`) and deterministic directory
//! walking (`ignore`), shared by the extractor host and the scope hashing code (ADR-012).
//!
//! # Pattern semantics
//!
//! * Patterns use `/` as the separator on every platform. `*` and `?` never cross a `/`; `**`
//!   matches any number of directories (including none, so `**/*.sql` matches `001.sql`);
//!   `[abc]`, `[0-9]`, `[!x]` are character classes; `{a,b}` is alternation; `\` escapes a
//!   metacharacter. Matching is case sensitive.
//! * A pattern **without** a `/` matches the file name at any depth (`*.sql` ≡ `**/*.sql`,
//!   gitignore style); a pattern with a `/` is anchored at the matched path's root. A leading
//!   `./` is ignored.
//! * Dot-files and dot-directories are ordinary names: `*` and `**` match them.
//!
//! # Walk semantics
//!
//! * **`per_file` scopes ([`walk_target_files`]):** files are visited in sorted order. Symlinked
//!   subdirectories below the target are not followed (symlinks to regular files contained inside
//!   `base` are treated as files); an in-project symlinked directory configured as the target
//!   itself (or as an ancestor of the target) is entered while still honouring `.gitignore` files
//!   from `base` down to the target and inside every walked subdirectory. `.gitignore` files are
//!   honoured even outside a git work tree; `.gitignore` files above `base`, global/user git
//!   excludes, and `.ignore` files are **not** consulted, so the file set never depends on the
//!   developer's machine. Tracked files stay in scope even when ignored. Directories named `.git` and `.siv` below the target are
//!   never entered (explicitly targeting a path inside one of them still enters it); non-gitignored
//!   directories such as `venv/` or `node_modules/` remain included unless ignored by `.gitignore`.
//!   A target directory that is itself matched by a `.gitignore` rule yields no files. Any target
//!   resolving outside `base` fails closed with [`StoreError::TargetEscapesProject`].
//! * **`per_target` scopes ([`walk_scope_files`], [`walk_scope_files_in_project`], and the host's
//!   `scope_files_filtered_in_project`):** `.gitignore` is **not** honoured; only `.siv` is
//!   skipped below the target root unless explicitly targeted (preserving historical `v1`
//!   selection and single-scope grouping for subdirectories such as `target/` or `venv/` until
//!   any noise-directory exclusion is adopted via an explicit, versioned opt-in); in-project
//!   symlinked directories are followed with loop protection; stray broken symlinks below the
//!   target root are ignored unless matched by non-empty `file_patterns`; and targets resolving
//!   outside the containment root fail closed with [`StoreError::TargetEscapesProject`].

use crate::error::{Result, StoreError};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Directory names never entered below a target while walking `per_file` scopes (which also
/// honour `.gitignore` from `base` downward; explicitly targeting inside one still enters it).
const PER_FILE_SKIPPED_DIRS: &[&str] = &[".git", ".siv"];

/// Directory names never entered below a target while walking `per_target` scopes (which do not
/// honour `.gitignore`; explicitly targeting inside `.siv` still enters it).
///
/// Only `.siv` (siv's own mutable cache directory) is skipped by default in `v1` so upgrades
/// preserve historical selection and single-scope grouping for legitimate subdirectories named
/// `target/`, `venv/`, etc.; expanded noise-directory exclusions are reserved for an explicit,
/// versioned opt-in.
const DIRECTORY_SKIPPED_DIRS: &[&str] = &[".siv"];

/// A compiled `file_patterns` list. An empty list matches every file.
#[derive(Debug, Clone)]
pub struct FilePatterns {
    set: Option<GlobSet>,
    // Literal directory prefixes, including the trailing slash. Empty means
    // at least one pattern might match at any depth, so traverse everything.
    prefixes: Vec<String>,
}

impl FilePatterns {
    /// Compiles `patterns`; fails with [`StoreError::InvalidFilePattern`] naming the bad one.
    pub fn new(patterns: &[String]) -> Result<Self> {
        if patterns.is_empty() {
            return Ok(Self {
                set: None,
                prefixes: vec![],
            });
        }
        let mut builder = GlobSetBuilder::new();
        let mut prefixes = Vec::new();
        for raw in patterns {
            let glob = compile(raw)?;
            // Stop before the first wildcard, class, alternation or escape.
            // Never use a partial component to prove a subtree irrelevant.
            let pattern = glob.glob();
            let end = pattern
                .find(['*', '?', '[', '{', '\\'])
                .unwrap_or(pattern.len());
            if let Some((directory, _)) = pattern[..end].rsplit_once('/') {
                prefixes.push(format!("{directory}/"));
            }
            builder.add(glob);
        }
        if prefixes.len() != patterns.len() {
            prefixes.clear();
        }
        let set = builder
            .build()
            .map_err(|e| StoreError::InvalidFilePattern {
                pattern: patterns.join(", "),
                reason: e.to_string(),
            })?;
        Ok(Self {
            set: Some(set),
            prefixes,
        })
    }

    fn may_match_below(&self, root: &Path, path: &Path) -> bool {
        if self.prefixes.is_empty() {
            return true;
        }
        // Match the logical spelling, including symlink aliases, exactly as
        // is_match does. The directory may contain a prefix or lie below it.
        let mut relative = rel_slash(root, path);
        relative.push('/');
        let dir = relative.trim_start_matches("./");
        self.prefixes
            .iter()
            .any(|p| p.starts_with(dir) || dir.starts_with(p))
    }

    /// `true` when no `file_patterns` were configured (matches every file).
    pub fn is_empty(&self) -> bool {
        self.set.is_none()
    }

    /// `rel_path` is `/`-separated (backslashes are normalised) and relative to the scan root.
    pub fn is_match(&self, rel_path: &str) -> bool {
        match &self.set {
            None => true,
            Some(set) => set.is_match(rel_path.replace('\\', "/").trim_start_matches("./")),
        }
    }
}

fn compile(raw: &str) -> Result<Glob> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let pattern = if body.contains('/') {
        body.to_string()
    } else {
        format!("**/{body}")
    };
    GlobBuilder::new(&pattern)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .map_err(|e| StoreError::InvalidFilePattern {
            pattern: raw.to_string(),
            reason: e.kind().to_string(),
        })
}

/// `true` when `patterns` is empty or `rel_path` matches at least one pattern (see the module
/// docs for the semantics). A pattern that does not compile matches nothing here; the extractor
/// host validates patterns up front with [`FilePatterns::new`] and reports them as errors.
pub fn matches_file_patterns(rel_path: &str, patterns: &[String]) -> bool {
    match FilePatterns::new(patterns) {
        Ok(p) => p.is_match(rel_path),
        Err(_) => false,
    }
}

/// Validated result of checking a configured extractor target against `project_root`.
pub(crate) struct ValidatedTarget {
    pub(crate) meta: std::fs::Metadata,
    /// `true` when the resolved logical path still traverses an in-project symlink (not popped
    /// back out by a subsequent `..`).
    pub(crate) saw_symlink: bool,
    /// Exact on-disk project-relative path preserving logical in-project symlink aliases while
    /// resolving `..` with POSIX semantics and correcting case-variant spellings on
    /// case-insensitive filesystems (e.g. macOS APFS).
    pub(crate) logical_rel: PathBuf,
    pub(crate) canon_target: PathBuf,
    pub(crate) canon_root: PathBuf,
}

impl ValidatedTarget {
    /// Returns the base-rooted effective path corresponding to `logical_rel`.
    pub(crate) fn effective_path(&self, base: &Path) -> PathBuf {
        if self.logical_rel.as_os_str().is_empty() {
            base.to_path_buf()
        } else {
            base.join(&self.logical_rel)
        }
    }
}

/// Returns the exact on-disk directory entry name for `seg` inside `parent_dir` when a
/// case-insensitive or Unicode-normalizing filesystem (such as macOS APFS) matched `seg` under
/// a different spelling. Preserves `seg` verbatim whenever an exact name match exists.
#[cfg(unix)]
fn exact_entry_name(
    parent_dir: &Path,
    seg: &std::ffi::OsStr,
    expected_meta: &std::fs::Metadata,
) -> std::ffi::OsString {
    use std::os::unix::fs::MetadataExt;
    if let Ok(rd) = std::fs::read_dir(parent_dir) {
        let mut inode_match: Option<std::ffi::OsString> = None;
        for entry in rd.flatten() {
            let name = entry.file_name();
            if name == seg {
                return name;
            }
            if inode_match.is_none()
                && let Ok(m) = entry.metadata()
                && m.dev() == expected_meta.dev()
                && m.ino() == expected_meta.ino()
            {
                inode_match = Some(name);
            }
        }
        if let Some(found) = inode_match {
            return found;
        }
    }
    seg.to_os_string()
}

#[cfg(not(unix))]
fn exact_entry_name(
    parent_dir: &Path,
    seg: &std::ffi::OsStr,
    _expected_meta: &std::fs::Metadata,
) -> std::ffi::OsString {
    if let Ok(rd) = std::fs::read_dir(parent_dir) {
        let mut ci_match: Option<std::ffi::OsString> = None;
        for entry in rd.flatten() {
            let name = entry.file_name();
            if name == seg {
                return name;
            }
            if ci_match.is_none()
                && let (Some(a), Some(b)) = (name.to_str(), seg.to_str())
                && a.eq_ignore_ascii_case(b)
            {
                ci_match = Some(name);
            }
        }
        if let Some(found) = ci_match {
            return found;
        }
    }
    seg.to_os_string()
}

/// For an absolute `target` whose textual prefix differs from `canon_root` only by a host
/// directory symlink (e.g. `/tmp/proj/sub` vs `/private/tmp/proj` on macOS), finds the ancestor
/// prefix of `target` that canonicalizes to `canon_root` and returns the remaining tail verbatim
/// (preserving `..` and symlink components for POSIX checking).
fn strip_equivalent_root_prefix(target: &Path, canon_root: &Path) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    let comps: Vec<_> = target.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        prefix.push(comp.as_os_str());
        if matches!(comp, Component::Normal(_) | Component::RootDir)
            && prefix.canonicalize().is_ok_and(|c| c == canon_root)
        {
            let mut tail = PathBuf::new();
            for rest in &comps[idx + 1..] {
                tail.push(rest.as_os_str());
            }
            return Some(tail);
        }
    }
    None
}

/// Validates a configured extractor target against `project_root` by walking every path
/// component from `project_root` down to `target` using POSIX path resolution (resolving each
/// symlink before applying any subsequent `..` segment rather than collapsing `..` lexically),
/// while tracking the exact on-disk logical path so in-project symlink aliases and anchored
/// `file_patterns` stay intact:
///
/// * Any `..` stepping above `project_root`, absolute path outside `project_root`, or any
///   final/intermediate symlink resolving outside `project_root` (even if a later `..` or
///   non-existent suffix follows) -> `Err(StoreError::TargetEscapesProject)`.
/// * Missing target (e.g. typo or deleted configured directory), broken final or intermediate
///   symlink, or non-directory intermediate component (`file/sub` or `file/../b`) ->
///   `Err(StoreError::TargetInaccessible)` so a broken or missing declared target never silently
///   degrades to partial coverage or prunes previously cached facts.
/// * Valid existing target resolving inside `project_root` (including in-project symlinks,
///   `link/../sibling` through an in-project symlink, `/tmp` vs `/private/tmp` equivalents, and
///   genuine empty directories) -> `Ok(ValidatedTarget)`.
fn check_target_contained(target: &Path, project_root: &Path) -> Result<ValidatedTarget> {
    let canon_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let clean_root = clean_lexical(project_root);

    let rel_path = if let Ok(rel) = target.strip_prefix(project_root) {
        rel.to_path_buf()
    } else if let Ok(rel) = target.strip_prefix(&canon_root) {
        rel.to_path_buf()
    } else if let Ok(rel) = target.strip_prefix(&clean_root) {
        rel.to_path_buf()
    } else if !target.is_absolute() {
        target.to_path_buf()
    } else if let Some(rel) = strip_equivalent_root_prefix(target, &canon_root) {
        rel
    } else {
        // Absolute path that does not share a prefix with `project_root` / `canon_root`.
        let resolved = target
            .canonicalize()
            .unwrap_or_else(|_| clean_lexical(target));
        return Err(StoreError::TargetEscapesProject {
            extractor: None,
            target: target.to_path_buf(),
            resolved,
            project_root: canon_root,
        });
    };

    let comps: Vec<_> = rel_path.components().collect();
    let mut phys_cur = canon_root.clone();
    let mut logical_rel = PathBuf::new();
    let mut saw_symlink = false;

    for (idx, comp) in comps.iter().enumerate() {
        let is_last = idx + 1 == comps.len();
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !phys_cur.pop() || !phys_cur.starts_with(&canon_root) {
                    return Err(StoreError::TargetEscapesProject {
                        extractor: None,
                        target: target.to_path_buf(),
                        resolved: phys_cur,
                        project_root: canon_root,
                    });
                }
                // Re-anchor the logical path onto the POSIX parent directory (`a/..` -> root,
                // `link/..` -> parent of `link`'s target); any subsequent symlink preserves its
                // own logical alias.
                logical_rel = phys_cur
                    .strip_prefix(&canon_root)
                    .unwrap_or(Path::new(""))
                    .to_path_buf();
                saw_symlink = false;
            }
            Component::Normal(seg) => {
                let parent = phys_cur.clone();
                phys_cur.push(seg);
                let lmeta = match std::fs::symlink_metadata(&phys_cur) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(StoreError::TargetInaccessible {
                            extractor: None,
                            target: target.to_path_buf(),
                            reason: format!(
                                "path '{}' does not exist under project root '{}'; fix the path or remove it from `targets` in siv/runtime.toml",
                                phys_cur.display(),
                                canon_root.display()
                            ),
                        });
                    }
                    Err(source) => {
                        return Err(StoreError::Io {
                            path: phys_cur,
                            source,
                        });
                    }
                };
                let exact_seg = exact_entry_name(&parent, seg, &lmeta);
                // `..` re-anchors `logical_rel` onto `phys_cur`, so it needs the on-disk name too.
                phys_cur = parent.join(&exact_seg);
                logical_rel.push(exact_seg);

                if lmeta.file_type().is_symlink() {
                    saw_symlink = true;
                    let canon_cur = match phys_cur.canonicalize() {
                        Ok(c) => c,
                        Err(e) => {
                            let kind = if is_last {
                                "broken symlink"
                            } else {
                                "broken intermediate symlink"
                            };
                            return Err(StoreError::TargetInaccessible {
                                extractor: None,
                                target: target.to_path_buf(),
                                reason: format!("{kind} at '{}': {e}", phys_cur.display()),
                            });
                        }
                    };
                    if !canon_cur.starts_with(&canon_root) {
                        return Err(StoreError::TargetEscapesProject {
                            extractor: None,
                            target: target.to_path_buf(),
                            resolved: canon_cur,
                            project_root: canon_root,
                        });
                    }
                    if !is_last {
                        let resolved_meta =
                            std::fs::metadata(&canon_cur).map_err(|source| StoreError::Io {
                                path: phys_cur.clone(),
                                source,
                            })?;
                        if !resolved_meta.is_dir() {
                            return Err(StoreError::TargetInaccessible {
                                extractor: None,
                                target: target.to_path_buf(),
                                reason: format!(
                                    "intermediate path '{}' is not a directory",
                                    phys_cur.display()
                                ),
                            });
                        }
                    }
                    // POSIX semantics: subsequent components (including `..`) resolve relative
                    // to the symlink's canonical target, while `logical_rel` keeps the alias.
                    phys_cur = canon_cur;
                } else if !is_last && !lmeta.is_dir() {
                    return Err(StoreError::TargetInaccessible {
                        extractor: None,
                        target: target.to_path_buf(),
                        reason: format!(
                            "intermediate path '{}' is not a directory",
                            phys_cur.display()
                        ),
                    });
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(StoreError::TargetEscapesProject {
                    extractor: None,
                    target: target.to_path_buf(),
                    resolved: target.to_path_buf(),
                    project_root: canon_root,
                });
            }
        }
    }

    let meta = std::fs::metadata(&phys_cur).map_err(|source| StoreError::Io {
        path: phys_cur.clone(),
        source,
    })?;
    let canon_target = phys_cur.canonicalize().map_err(|source| StoreError::Io {
        path: phys_cur.clone(),
        source,
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(StoreError::TargetEscapesProject {
            extractor: None,
            target: target.to_path_buf(),
            resolved: canon_target,
            project_root: canon_root,
        });
    }
    Ok(ValidatedTarget {
        meta,
        saw_symlink,
        logical_rel,
        canon_target,
        canon_root,
    })
}

/// Validates a configured extractor target against `project_root` (containment and accessibility)
/// and returns its resolved metadata and canonical path inside `project_root`.
pub(crate) fn validate_target_contained(
    target: &Path,
    project_root: &Path,
) -> Result<ValidatedTarget> {
    check_target_contained(target, project_root)
}

/// Lists the regular files under `target` (or `target` itself when it is a file), sorted, honouring
/// the walk semantics in the module docs. `base` is the directory whose `.gitignore` rules apply
/// (normally the project root); `target` must exist and resolve within `base`, otherwise
/// [`StoreError::TargetInaccessible`] or [`StoreError::TargetEscapesProject`] is returned.
pub fn walk_target_files(base: &Path, target: &Path) -> Result<Vec<PathBuf>> {
    Ok(
        walk_with_index(base, target, &mut crate::git::Index::default())?
            .into_iter()
            .map(|file| file.path)
            .collect(),
    )
}

/// Only a regular entry seen by the non-following walk has an exact leaf name
/// from the directory itself. Git-only paths, aliases and explicit files still
/// require full resolution.
pub(crate) struct DiscoveredFile {
    pub(crate) path: PathBuf,
    regular_entry: bool,
}

impl DiscoveredFile {
    fn unresolved(path: PathBuf) -> Self {
        Self {
            path,
            regular_entry: false,
        }
    }

    /// Share parent resolution among adjacent siblings in one fingerprint batch.
    /// Recheck the leaf without following links in case it changed since discovery.
    pub(crate) fn canonical_path<'a>(
        &'a self,
        checked_parent: &mut Option<&'a Path>,
    ) -> Option<PathBuf> {
        if self.regular_entry
            && let Some(parent) = self.path.parent()
        {
            if *checked_parent != Some(parent) {
                *checked_parent = parent
                    .canonicalize()
                    .ok()
                    .filter(|p| p.as_os_str() == parent.as_os_str())
                    .map(|_| parent);
            }
            if checked_parent.is_some() && self.path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return Some(self.path.clone());
            }
        }
        self.path.canonicalize().ok()
    }
}

pub(crate) fn walk_with_index(
    base: &Path,
    target: &Path,
    index: &mut crate::git::Index,
) -> Result<Vec<DiscoveredFile>> {
    let checked = check_target_contained(target, base)?;
    let walk_target = checked.effective_path(base);
    if checked.meta.is_file() {
        return Ok(vec![DiscoveredFile::unresolved(walk_target)]);
    }
    if !checked.meta.is_dir() {
        return Ok(Vec::new());
    }
    // When `walk_target` traverses an in-project symlink (e.g. `db/internal` or `a/../linked/sub`),
    // `WalkBuilder::new(base)` with `follow_links(false)` would stop at the symlink entry. Walk
    // from `walk_target` using an explicit `.gitignore` stack rooted at `base` so root and
    // intermediate `.gitignore` files (never above `base`) apply uniformly alongside `.gitignore`
    // files inside `walk_target` and its subdirectories, while preserving logical symlink aliases.
    let mut files = if checked.saw_symlink || !walk_target.starts_with(base) {
        walk_symlinked_target_with_gitignore(base, &walk_target, &checked.canon_root)?
            .into_iter()
            .map(DiscoveredFile::unresolved)
            .collect()
    } else {
        walk_regular_target_with_gitignore(base, &walk_target, &checked.canon_root)?
    };
    // A tracked path can lie beneath an ignored directory. Consult the index
    // separately, retaining only existing, contained files in the selected subtree.
    let logical = walk_target.strip_prefix(base).ok();
    let physical = checked.canon_target.strip_prefix(&checked.canon_root).ok();
    if crate::git::in_worktree(base) {
        let io = |source| StoreError::Io {
            path: base.into(),
            source,
        };
        let tracked = index.tracked(base).map_err(io)?;
        // Already selected by the contained tree walk: avoid repeating stat and
        // canonicalization for every tracked file on every warm pre-commit run.
        let walked: HashSet<_> = files
            .iter()
            .filter_map(|file| file.path.strip_prefix(&walk_target).ok())
            .collect();
        let mut index_only = Vec::new();
        for rel in tracked {
            let relative = |prefix| rel.strip_prefix(prefix).ok();
            let Some(subpath) = logical
                .and_then(relative)
                .or_else(|| physical.and_then(relative))
            else {
                continue;
            };
            if walked.contains(subpath)
                || subpath
                    .components()
                    .any(|c| c.as_os_str() == ".siv" || c.as_os_str() == ".git")
            {
                continue;
            }
            let path = walk_target.join(subpath);
            if path.is_file()
                && path
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(&checked.canon_root))
            {
                index_only.push(DiscoveredFile::unresolved(path));
            }
        }
        files.extend(index_only);
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    Ok(files)
}

fn walk_regular_target_with_gitignore(
    base: &Path,
    walk_target: &Path,
    canon_root: &Path,
) -> Result<Vec<DiscoveredFile>> {
    let target_owned = walk_target.to_path_buf();
    let target_depth = walk_target
        .strip_prefix(base)
        .expect("target below base")
        .components()
        .count();

    let mut builder = WalkBuilder::new(base);
    builder
        .hidden(false)
        .parents(false)
        .ignore(false)
        .git_global(false)
        .git_exclude(false)
        .git_ignore(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(move |entry| {
            // Prune siblings on the way to the target. Below it, every entry
            // is already in scope; avoid comparing entire paths per file.
            if entry.depth() <= target_depth {
                return target_owned.starts_with(entry.path());
            }
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            let name = entry.file_name().to_str().unwrap_or("");
            !(is_dir && PER_FILE_SKIPPED_DIRS.contains(&name)) && name != ".git"
        });

    let mut files = Vec::new();
    for entry in builder.build() {
        let entry = entry.map_err(|e| StoreError::Io {
            path: walk_target.to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        })?;
        if entry.depth() < target_depth {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            Some(t) if t.is_file() => files.push(DiscoveredFile {
                path: path.to_path_buf(),
                // Other platforms may have reparse points or different canonical spellings.
                regular_entry: cfg!(unix),
            }),
            Some(t)
                if t.is_symlink()
                    && path.is_file()
                    && path.canonicalize().is_ok_and(|c| c.starts_with(canon_root)) =>
            {
                files.push(DiscoveredFile::unresolved(path.to_path_buf()));
            }
            _ => {}
        }
    }
    Ok(files)
}

/// Lists regular files under `dir` for a `per_target`-scoped walk contained within `dir`.
///
/// The extractor host (`siv_store::scope_files_filtered_in_project`) computes the `per_target`
/// scope list once against `project_root` and `file_patterns` and uses that list both for the
/// scope's cache hash and for `targets[].files` in the stdin payload (ADR-012 payload v1):
/// `.gitignore` is **not** honoured; only `.siv` is skipped at `depth > 0` (preserving historical
/// selection and single-scope grouping in `v1`, while an explicit target inside `.siv` is still
/// entered); symlinks resolving within the containment root are followed (with loop protection),
/// while symlinks escaping it are never followed; directly targeted broken symlinks and escaping
/// targets always fail closed; stray broken symlinks below the target root are ignored unless
/// `scope_files_filtered_in_project` is given non-empty `file_patterns` matching their path. Cache
/// soundness relies on the extractor reading only `targets[].files` (v1 extractors are native
/// subprocesses without filesystem sandboxing). Sorted, so the hash is deterministic. Compare
/// [`walk_target_files`] (`per_file` scopes) and [`walk_scope_files_in_project`] (containment
/// against `project_root`).
pub fn walk_scope_files(dir: &Path) -> Result<Vec<PathBuf>> {
    walk_scope_files_in_project(dir, dir)
}

/// Like [`walk_scope_files`], except symlink containment is checked against `project_root`
/// instead of `dir` (so a target such as `db` may link to `../shared/schema.sql` inside the
/// project, while links escaping `project_root` are never followed).
pub fn walk_scope_files_in_project(dir: &Path, project_root: &Path) -> Result<Vec<PathBuf>> {
    walk_scope_files_inner(dir, project_root, None).map(|(_, files)| files)
}

/// Internal entry point sharing one walk between scope listing and broken-symlink filtering:
/// returns `(effective_dir, files)` so callers compute paths relative to the resolved walk root
/// (matching equivalent paths like `a/../b`, `link/../empty`, or case-variant spellings).
/// When `patterns` is `Some` and non-empty, a broken symlink matching those patterns fails closed,
/// while non-matching broken symlinks are ignored silently.
pub(crate) fn walk_scope_files_with_patterns(
    dir: &Path,
    project_root: &Path,
    patterns: &FilePatterns,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    walk_scope_files_inner(dir, project_root, Some(patterns))
}

fn walk_scope_files_inner(
    dir: &Path,
    project_root: &Path,
    patterns: Option<&FilePatterns>,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let checked = check_target_contained(dir, project_root)?;
    let walk_dir = checked.effective_path(project_root);
    if checked.meta.is_file() {
        return Ok((walk_dir.clone(), vec![walk_dir]));
    }
    if !checked.meta.is_dir() {
        return Ok((walk_dir, Vec::new()));
    }
    let mut active_ancestors = HashSet::new();
    active_ancestors.insert(checked.canon_target);
    let patterns = patterns.filter(|p| !p.is_empty());
    let mut files = Vec::new();
    visit_scope_dir(
        &walk_dir,
        &walk_dir,
        &checked.canon_root,
        patterns,
        &mut active_ancestors,
        &mut files,
    )?;
    files.sort();
    Ok((walk_dir, files))
}

fn visit_scope_dir(
    root_dir: &Path,
    current_dir: &Path,
    canon_root: &Path,
    patterns: Option<&FilePatterns>,
    active_ancestors: &mut HashSet<PathBuf>,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    let rd = std::fs::read_dir(current_dir).map_err(|source| StoreError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    for item in rd {
        let entry = item.map_err(|source| StoreError::Io {
            path: current_dir.to_path_buf(),
            source,
        })?;
        entries.push(entry.path());
    }
    entries.sort();

    for path in entries {
        let lmeta = std::fs::symlink_metadata(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if lmeta.file_type().is_symlink() {
            let resolved = match path.canonicalize() {
                Ok(r) => r,
                Err(source) => {
                    if is_broken_symlink(&path) {
                        if let Some(matcher) = patterns
                            && matcher.is_match(&rel_slash(root_dir, &path))
                        {
                            return Err(StoreError::Io { path, source });
                        }
                        continue;
                    }
                    return Err(StoreError::Io { path, source });
                }
            };
            // Check containment before reading metadata or entering the target.
            if !resolved.starts_with(canon_root) {
                continue;
            }
            let target_meta = std::fs::metadata(&resolved).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            if target_meta.is_dir() {
                if DIRECTORY_SKIPPED_DIRS.contains(&name)
                    || patterns.is_some_and(|p| !p.may_match_below(root_dir, &path))
                {
                    continue;
                }
                if !active_ancestors.insert(resolved.clone()) {
                    continue;
                }
                let res = visit_scope_dir(
                    root_dir,
                    &path,
                    canon_root,
                    patterns,
                    active_ancestors,
                    files,
                );
                active_ancestors.remove(&resolved);
                res?;
            } else if target_meta.is_file() {
                files.push(path);
            }
        } else if lmeta.file_type().is_dir() {
            if DIRECTORY_SKIPPED_DIRS.contains(&name)
                || patterns.is_some_and(|p| !p.may_match_below(root_dir, &path))
            {
                continue;
            }
            let canon_child = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !active_ancestors.insert(canon_child.clone()) {
                continue;
            }
            let res = visit_scope_dir(
                root_dir,
                &path,
                canon_root,
                patterns,
                active_ancestors,
                files,
            );
            active_ancestors.remove(&canon_child);
            res?;
        } else if lmeta.file_type().is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn rel_slash(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_broken_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) && !path.exists()
}

/// Collapses `.` and normal-component `..` segments lexically without touching the filesystem
/// (preserving symlinks on the logical path).
fn clean_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn load_gitignore(dir: &Path) -> Option<Gitignore> {
    let gi_path = dir.join(".gitignore");
    if !gi_path.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dir);
    let _ = builder.add(&gi_path);
    builder.build().ok()
}

/// Evaluates `path` against `stack` from deepest `.gitignore` to shallowest (git precedence).
fn is_gitignored(stack: &[Gitignore], path: &Path, is_dir: bool) -> bool {
    for gi in stack.iter().rev() {
        match gi.matched(path, is_dir) {
            ignore::Match::Ignore(_) => return true,
            ignore::Match::Whitelist(_) => return false,
            ignore::Match::None => {}
        }
    }
    false
}

/// Walks an in-project symlinked directory target (or a directory beneath an in-project symlinked
/// ancestor) for `per_file` scopes while preserving uniform `.gitignore` semantics from `base`
/// down to `target` and into every walked subdirectory (never consulting `.gitignore` above
/// `base`, global excludes, or `.ignore` files).
fn walk_symlinked_target_with_gitignore(
    base: &Path,
    target: &Path,
    canon_root: &Path,
) -> Result<Vec<PathBuf>> {
    let clean_base = clean_lexical(base);
    let clean_target = clean_lexical(target);
    let mut stack: Vec<Gitignore> = Vec::new();

    // Load `.gitignore` at `base`, then descend lexically toward `target`, checking whether any
    // ancestor directory (or `target` itself) is ignored by an ancestor `.gitignore`.
    if let Some(gi) = load_gitignore(&clean_base) {
        stack.push(gi);
    }
    if let Ok(rel) = clean_target.strip_prefix(&clean_base) {
        let mut cur = clean_base.clone();
        let comps: Vec<_> = rel.components().collect();
        for (idx, comp) in comps.iter().enumerate() {
            cur.push(comp.as_os_str());
            if is_gitignored(&stack, &cur, true) {
                return Ok(Vec::new());
            }
            let is_last = idx + 1 == comps.len();
            if !is_last && let Some(gi) = load_gitignore(&cur) {
                stack.push(gi);
            }
        }
    }

    let mut files = Vec::new();
    visit_per_file_dir(&clean_target, canon_root, &mut stack, &mut files)?;
    files.sort();
    Ok(files)
}

fn visit_per_file_dir(
    dir: &Path,
    canon_root: &Path,
    stack: &mut Vec<Gitignore>,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    let pushed = if let Some(gi) = load_gitignore(dir) {
        stack.push(gi);
        true
    } else {
        false
    };

    let res = (|| -> Result<()> {
        let rd = std::fs::read_dir(dir).map_err(|source| StoreError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let mut entries = Vec::new();
        for item in rd {
            let entry = item.map_err(|source| StoreError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            entries.push(entry.path());
        }
        entries.sort();

        for path in entries {
            let lmeta = std::fs::symlink_metadata(&path).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if lmeta.file_type().is_dir() {
                if PER_FILE_SKIPPED_DIRS.contains(&name) || name == ".git" {
                    continue;
                }
                if is_gitignored(stack, &path, true) {
                    continue;
                }
                visit_per_file_dir(&path, canon_root, stack, files)?;
            } else if lmeta.file_type().is_file() {
                if !is_gitignored(stack, &path, false) {
                    files.push(path);
                }
            } else if lmeta.file_type().is_symlink() {
                // Do not follow symlinked subdirectories below the target; keep in-project
                // symlinks to regular files unless git-ignored.
                if path.is_file()
                    && path.canonicalize().is_ok_and(|c| c.starts_with(canon_root))
                    && !is_gitignored(stack, &path, false)
                {
                    files.push(path);
                }
            }
        }
        Ok(())
    })();

    if pushed {
        stack.pop();
    }
    res
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn only_regular_walk_entries_share_a_resolved_parent() {
        let root = std::env::temp_dir().join(format!("siv_walk_parent_{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let dir = root.join("src");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a"), "a").unwrap();
        fs::write(dir.join("b"), "b").unwrap();
        symlink("a", dir.join("link")).unwrap();
        symlink("src", root.join("alias")).unwrap();

        let walk = |target: &Path| {
            walk_with_index(&root, target, &mut crate::git::Index::default()).unwrap()
        };
        let files = walk(&dir);
        assert_eq!(files.len(), 3);
        let mut parent = None;
        for file in &files[..2] {
            assert!(file.regular_entry);
            assert_eq!(file.canonical_path(&mut parent).as_ref(), Some(&file.path));
            assert_eq!(parent, Some(dir.as_path()));
        }
        assert!(!files[2].regular_entry);
        assert_eq!(files[2].canonical_path(&mut parent), Some(dir.join("a")));
        assert!(!walk(&dir.join("a"))[0].regular_entry);
        let aliases = walk(&root.join("alias"));
        assert_eq!(aliases.len(), 3);
        for file in &aliases {
            assert!(!file.regular_entry);
            assert_eq!(
                file.canonical_path(&mut None),
                file.path.canonicalize().ok()
            );
        }

        // A regular leaf can disappear or become a link after the walk.
        fs::remove_file(dir.join("b")).unwrap();
        assert_eq!(files[1].canonical_path(&mut parent), None);
        symlink("a", dir.join("b")).unwrap();
        assert_eq!(files[1].canonical_path(&mut parent), Some(dir.join("a")));

        // A different parent resolution at fingerprint time disables reuse.
        fs::rename(&dir, root.join("moved")).unwrap();
        symlink("moved", &dir).unwrap();
        assert_eq!(
            files[0].canonical_path(&mut None),
            Some(root.join("moved/a"))
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
#[test]
fn prune_only_when_every_pattern_has_an_incompatible_directory_prefix() {
    let root = Path::new("root");
    let scan = |patterns: &[&str], dir: &str| {
        let patterns = patterns.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        FilePatterns::new(&patterns)
            .unwrap()
            .may_match_below(root, &root.join(dir))
    };
    let nested = &["./src/pkg/**/item.rs", "lib/[ab]/*.py"];
    for dir in ["src", "src/pkg", "src/pkg/sub", "lib", "lib/a"] {
        assert!(scan(nested, dir), "{dir}");
    }
    for dir in ["src/packages", "src/pkg2", "library", "out"] {
        assert!(!scan(nested, dir), "{dir}");
    }
    for pattern in [
        "*.rs",
        "./*.rs",
        "**/item.rs",
        "a*/b",
        "?/b",
        "{a,b}/c",
        "[ab]/c",
        r"a\*/b",
    ] {
        assert!(scan(&["src/**/*.rs", pattern], "out"), "{pattern}");
    }
    assert!(scan(&[], "anything"));
}

#[cfg(test)]
#[test]
fn pruned_directory_inventory_matches_a_full_walk_then_filter() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("siv_pruned_walk_{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let target = root.join("module");
    for file in [
        "src/pkg/lib.rs",
        "src/pkg/sub/main.rs",
        "src/pkg2/main.rs",
        "src/skip.txt",
        "lib/b/a.py",
        "lib/a/x.rs",
        "lib/.hidden/test.py",
        "outside/test.py",
        "root.py",
    ] {
        let path = target.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("outside", target.join("alias")).unwrap();
        symlink("../..", target.join("src/pkg/loop")).unwrap();
        fs::create_dir(target.join(r"src\pkg")).unwrap();
        fs::write(target.join(r"src\pkg/lib.rs"), "backslash").unwrap();
    }
    let full = walk_scope_files_in_project(&target, &root).unwrap();
    for patterns in [
        vec!["./src/pkg/**/*.rs", "lib/{a,b}/*.py"],
        vec!["src/**/main.rs", "lib/[ab]/?.rs", "alias/**/*.py"],
        vec!["lib/.hidden/test.py", "outside/**"],
        vec!["src/*/*.rs", "*.py"],
        vec!["**/*.py", "src/pkg/lib.rs"],
        vec!["missing/**/*.py"],
        vec![],
    ] {
        let patterns = patterns.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let matcher = FilePatterns::new(&patterns).unwrap();
        let expected = full
            .iter()
            .map(|p| (p.clone(), rel_slash(&target, p)))
            .filter(|(_, rel)| matcher.is_match(rel))
            .collect::<Vec<_>>();
        let actual = crate::scope_files_filtered_in_project(&target, &root, &patterns).unwrap();
        assert_eq!(actual, expected, "{patterns:?}");
    }
    fs::remove_dir_all(root).unwrap();
}
