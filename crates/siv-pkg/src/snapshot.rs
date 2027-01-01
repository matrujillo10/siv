//! File inputs of indexed and protected verifiers.
use crate::{LoadedProject, PkgError, Result};
use siv_ir::manifest::DepsManifest;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Check every declared package before resolving any Git dependency or reading
/// verifier code. Both staged runs and governance use an isolated checkout.
/// The project may be a subdirectory with packages in sibling directories.
pub fn check_dependencies(project: &Path, repo: &Path) -> Result<()> {
    let dir = project.join("siv");
    let deps: DepsManifest = crate::loader::read_toml(&dir.join("deps.toml"))?;
    for (name, dep) in deps
        .rulesets
        .iter()
        .chain(&deps.presets)
        .chain(&deps.extractors)
    {
        if let Some(rel) = &dep.path {
            let local = Path::new(rel);
            let indexed = !local.is_absolute()
                && dir.join(local).canonicalize().map_err(|err| {
                    PkgError::SnapshotDependency(format!(
                        "dependency {name} at {rel:?} cannot be resolved in the Git snapshot: {err}"
                    ))
                })?.starts_with(repo);
            if !indexed {
                return Err(PkgError::SnapshotDependency(format!(
                    "dependency {name} at {rel:?} must resolve inside its Git snapshot. Use a path relative to siv/deps.toml and stage the package"
                )));
            }
        }
        if dep.git.is_some()
            && !dep
                .rev
                .as_ref()
                .is_some_and(|r| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(PkgError::SnapshotDependency(format!(
                "Git dependency {name} requires a full commit SHA"
            )));
        }
    }
    Ok(())
}

/// A staged symlink must not pull policy or an extractor helper from the
/// live worktree. Inspect only the verifier and its declared inputs. Permit
/// relative links to sibling packages elsewhere in the same indexed repo.
pub fn check_staged_files(project: &LoadedProject, repo: &Path) -> Result<()> {
    let mut roots = vec![project.root.join("siv")];
    roots.extend(project.rulesets.values().map(|p| p.root.clone()));
    roots.extend(project.presets.values().map(|p| p.root.clone()));
    for extractor in project.extractors.values() {
        roots.push(extractor.root.clone());
        for dep in &extractor.manifest.extractor.dependencies {
            roots.push(extractor.root.join(dep));
        }
    }
    let mut visited = BTreeSet::new();
    for root in roots {
        check_tree(repo, &root, &mut visited)?;
    }
    Ok(())
}

fn check_tree(repo: &Path, path: &Path, visited: &mut BTreeSet<PathBuf>) -> Result<()> {
    let io = |source| PkgError::Io {
        path: path.to_owned(),
        source,
    };
    let actual = path.canonicalize().map_err(io)?;
    if !actual.starts_with(repo) {
        return Err(PkgError::SnapshotDependency(format!(
            "staged verifier input {} resolves outside the Git snapshot. Use a relative path or link to a staged file",
            path.display()
        )));
    }
    if !actual.is_dir() || !visited.insert(actual.clone()) {
        return Ok(());
    }
    let mut children = Vec::new();
    for entry in fs::read_dir(&actual).map_err(io)? {
        let entry = entry.map_err(io)?;
        if entry.file_name() != ".git"
            && entry.file_name() != ".siv"
            && !entry.file_type().map_err(io)?.is_file()
        {
            children.push(entry.path());
        }
    }
    children.sort();
    for child in children {
        check_tree(repo, &child, visited)?;
    }
    Ok(())
}
