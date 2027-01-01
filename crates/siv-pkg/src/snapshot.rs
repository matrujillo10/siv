//! File inputs of indexed and protected verifiers.
use crate::{LoadedProject, PkgError, Result};
use siv_ir::manifest::{BackendExecution, DepsManifest};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Check every declared package before resolving any Git dependency or reading
/// verifier code. Both staged runs and governance use an isolated checkout.
/// The project may be a subdirectory with packages in sibling directories.
pub(crate) fn check_dependencies(deps: &DepsManifest, dir: &Path, repo: &Path) -> Result<()> {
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
            && !dep.rev.as_ref().is_some_and(|r| {
                matches!(r.len(), 40 | 64) && r.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return Err(PkgError::SnapshotDependency(format!(
                "Git dependency {name} requires a full commit SHA"
            )));
        }
    }
    Ok(())
}

/// Follow the same package and working-directory order as command execution.
/// Bare programs come from PATH. Other local inputs must belong to the verifier.
fn command_files(command: &[String], package: &Path, project: &Path, formal: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for (i, value) in command.iter().enumerate() {
        let arg = Path::new(value);
        if i == 0 && arg.components().count() == 1 {
            continue;
        }
        if (i != 0 || formal) && package.join(arg).is_file() {
            files.push(package.join(arg));
            continue;
        }
        let file = project.join(arg);
        if (i == 0 && arg.components().count() > 1)
            || ((i != 0 || formal) && file.is_file())
            || arg.is_absolute()
            || arg
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            files.push(file);
        }
    }
    files
}

/// A project-relative solver is part of the selected verifier. A sibling
/// tool in the same repository is valid, including in a nested project.
fn check_solver(project: &LoadedProject, repo: &Path) -> Result<()> {
    let Some(relative) = project.runtime.solver.project_relative_binary() else {
        return Ok(());
    };
    let binary = project.root.join(relative).canonicalize().map_err(|err| {
        PkgError::SnapshotDependency(format!(
            "solver {} cannot be resolved in the Git snapshot: {err}",
            relative.display()
        ))
    })?;
    if !binary.starts_with(repo) || !binary.is_file() {
        return Err(PkgError::SnapshotDependency(format!(
            "solver {} must resolve to a file inside the Git snapshot",
            relative.display()
        )));
    }
    Ok(())
}

/// A pinned Git dependency has its own checkout. It can share files across
/// subpackages in that checkout, but cannot use a different dependency's files.
pub(crate) fn check_files(project: &LoadedProject, repo: &Path, cache: &Path) -> Result<()> {
    check_solver(project, repo)?;
    let mut visited = BTreeSet::new();
    check_tree(repo, &project.root.join("siv"), &mut visited)?;
    let git_cache = cache.join(".siv/git-cache");
    let mut check = |package: &Path, files: Vec<PathBuf>| {
        let root = resolve(package)?;
        let bound = match root
            .strip_prefix(&git_cache)
            .ok()
            .and_then(|p| p.iter().next())
        {
            Some(checkout) => git_cache.join(checkout),
            None => repo.to_owned(),
        };
        check_tree(&bound, &root, &mut visited)?;
        for file in files {
            check_tree(&bound, &file, &mut visited)?;
        }
        Ok::<_, PkgError>(())
    };
    for pkg in project.rulesets.values() {
        let mut files = Vec::new();
        for backend in &pkg.backends {
            if let BackendExecution::Formal { command } = &backend.manifest.execution {
                files.extend(command_files(command, &backend.dir, &project.root, true));
            }
        }
        check(&pkg.root, files)?;
    }
    for pkg in project.presets.values() {
        check(&pkg.root, Vec::new())?;
    }
    for pkg in project.extractors.values() {
        let config = &pkg.manifest.extractor;
        let mut files = command_files(&config.command, &pkg.root, &project.root, false);
        files.extend(config.dependencies.iter().map(|dep| pkg.root.join(dep)));
        check(&pkg.root, files)?;
    }
    Ok(())
}

fn resolve(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|err| {
        PkgError::SnapshotDependency(format!(
            "cannot resolve verifier input {} inside its Git snapshot: {err}",
            path.display()
        ))
    })
}

fn check_tree(repo: &Path, path: &Path, visited: &mut BTreeSet<PathBuf>) -> Result<()> {
    let io = |source| PkgError::Io {
        path: path.to_owned(),
        source,
    };
    let actual = resolve(path)?;
    if !actual.starts_with(repo) {
        return Err(PkgError::SnapshotDependency(format!(
            "verifier input {} resolves outside the Git snapshot. Use a relative path to an indexed file or a tool name on PATH",
            path.display()
        )));
    }
    if !actual.is_dir() || !visited.insert(actual.clone()) {
        return Ok(());
    }
    let mut children = Vec::new();
    for entry in fs::read_dir(&actual).map_err(io)? {
        let entry = entry.map_err(io)?;
        let kind = entry.file_type().map_err(io)?;
        // Only real metadata directories are exempt. A link must be
        // resolved against its snapshot regardless of its spelling.
        if kind.is_file()
            || (kind.is_dir() && (entry.file_name() == ".git" || entry.file_name() == ".siv"))
        {
            continue;
        }
        children.push(entry.path());
    }
    children.sort();
    for child in children {
        check_tree(repo, &child, visited)?;
    }
    Ok(())
}
