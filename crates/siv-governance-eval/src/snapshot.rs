//! A comparison owns its workspaces. Do not add worktrees to the user's repository.
use crate::Options;
use anyhow::{Context, Result, bail, ensure};
use siv_governance::report::RevisionContext;
use siv_ir::manifest::DepsManifest;
use siv_pkg::LoadedProject;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Scratch(pub PathBuf);
impl Scratch {
    pub fn new() -> Result<Self> {
        let base = std::env::temp_dir().canonicalize()?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for i in 0..1024 {
            let dir = base.join(format!("siv-governance-{}-{i}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bail!("cannot allocate temporary governance directory")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("launching Git")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}
fn commit(repo: &Path, name: &str) -> Result<String> {
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )
}
fn checkout(repo: &Path, dest: &Path, sha: &str) -> Result<()> {
    git(
        repo,
        &[
            "clone",
            "--quiet",
            "--shared",
            "--no-checkout",
            "--",
            ".",
            dest.to_str().context("non-UTF8 scratch path")?,
        ],
    )?;
    git(dest, &["checkout", "--quiet", "--detach", sha, "--"])?;
    Ok(())
}

pub struct Roots {
    pub reference: PathBuf,
    pub proposed: PathBuf,
    pub repository: PathBuf,
    pub base_repo: PathBuf,
}

pub fn resolve(opts: &Options, scratch: &Path, context: &mut RevisionContext) -> Result<Roots> {
    let project = opts.project.canonicalize()?;
    let repo = PathBuf::from(git(&project, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let relative = project.strip_prefix(&repo)?;
    let head = commit(&repo, "HEAD")?;
    context.head_sha = head.clone();
    let mut candidate_repo = repo.clone();
    if let Some(pr) = &opts.pull_request {
        context.repository = Some(pr.repository.clone());
        context.pr = Some(pr.number);
        context.head_sha = pr.head.clone();
        context.base_sha = pr.base.clone();
        context.merge_sha = Some(pr.merge.clone());
        ensure!(
            head == pr.merge
                && commit(&repo, "HEAD^1")? == pr.base
                && commit(&repo, "HEAD^2")? == pr.head,
            "expected the clean PR merge with the specified base and head as its parents"
        );
        if let Some(against) = &opts.against {
            ensure!(
                commit(&repo, against)? == pr.base,
                "--against differs from PR base"
            );
        }
        candidate_repo = scratch.join("proposed");
        checkout(&repo, &candidate_repo, &head)?;
    } else {
        context.base_sha = match &opts.against {
            Some(reference) => commit(&repo, reference)?,
            None => {
                let upstream = git(
                    &repo,
                    &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
                )
                .or_else(|_| commit(&repo, "origin/main"))
                .or_else(|_| commit(&repo, "main"))
                .context("no default branch available, specify --against")?;
                git(&repo, &["merge-base", &upstream, &head])?
            }
        };
    }
    let base_repo = scratch.join("reference");
    checkout(&repo, &base_repo, &context.base_sha)?;
    Ok(Roots {
        reference: base_repo.join(relative),
        proposed: candidate_repo.join(relative),
        repository: candidate_repo,
        base_repo,
    })
}

/// The loader enforces manifest syntax. These extra requirements apply to governance only.
pub fn check_dependencies(project: &Path, repo: &Path) -> Result<()> {
    let deps: DepsManifest = toml::from_str(&fs::read_to_string(project.join("siv/deps.toml"))?)?;
    for (name, dep) in deps
        .rulesets
        .iter()
        .chain(&deps.presets)
        .chain(&deps.extractors)
    {
        if let Some(rel) = &dep.path {
            ensure!(
                !Path::new(rel).is_absolute()
                    && project
                        .join("siv")
                        .join(rel)
                        .canonicalize()
                        .with_context(|| format!(
                            "dependency {name} at {rel:?} cannot be resolved"
                        ))?
                        .starts_with(repo),
                "dependency {name} at {rel:?} must resolve inside its Git snapshot"
            );
        }
        if dep.git.is_some() {
            ensure!(
                dep.rev
                    .as_ref()
                    .is_some_and(|r| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit())),
                "Git dependency {name} requires a full commit SHA"
            );
        }
    }
    Ok(())
}
pub fn verify_loaded(p: &LoadedProject, repo: &Path, cache: &Path) -> Result<()> {
    for (deps, roots) in [
        (
            &p.deps.rulesets,
            p.rulesets
                .iter()
                .map(|(k, v)| (k, &v.root))
                .collect::<std::collections::BTreeMap<_, _>>(),
        ),
        (
            &p.deps.presets,
            p.presets.iter().map(|(k, v)| (k, &v.root)).collect(),
        ),
        (
            &p.deps.extractors,
            p.extractors.iter().map(|(k, v)| (k, &v.root)).collect(),
        ),
    ] {
        for (alias, spec) in deps {
            if let (Some(_), Some(pin)) = (&spec.git, &spec.rev) {
                let root = roots.get(alias).context("Git package not loaded")?;
                ensure!(
                    root.canonicalize()?.starts_with(cache)
                        && commit(root, "HEAD")?.eq_ignore_ascii_case(pin),
                    "dependency {alias} did not resolve to its pinned commit"
                );
            }
        }
    }
    for (name, ext) in &p.extractors {
        let root = ext.root.canonicalize()?;
        let bound = package_boundary(&root, repo, cache)?;
        for dep in &ext.manifest.extractor.dependencies {
            ensure!(
                !Path::new(dep).is_absolute() && root.join(dep).canonicalize()?.starts_with(&bound),
                "extractor dependency {name}/{dep} escapes its repository"
            );
        }
    }
    Ok(())
}

/// A pinned Git package has its own repository, separate from the consumer.
pub fn package_boundary(package: &Path, repo: &Path, cache: &Path) -> Result<PathBuf> {
    let root = package.canonicalize()?;
    let bound = if root.starts_with(cache) {
        let checkout =
            PathBuf::from(git(&root, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
        ensure!(
            checkout.starts_with(cache),
            "unexpected Git dependency checkout"
        );
        checkout
    } else {
        repo.into()
    };
    ensure!(
        root.starts_with(&bound),
        "package {} escapes its Git snapshot",
        package.display()
    );
    Ok(bound)
}
