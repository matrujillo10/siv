//! Git supplies the reference tree and, in staged mode, the entire candidate tree.
//! Keep scratch state private to a run. SIV owns no history or checkout in the user's repo.

use crate::git::git;
use std::{
    fs,
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
    process::Command,
};

/// Keeps both project roots alive through discovery, hashing and extractor execution.
pub struct TemporalSnapshot {
    _scratch: Scratch,
    base: String,
    candidate: PathBuf,
    previous: PathBuf,
    index_tree: Option<String>,
}

impl TemporalSnapshot {
    /// Resolve the chosen reference exactly once. Configured and explicit refs share this path.
    pub fn prepare(project: &Path, against: &str, staged: bool) -> io::Result<Self> {
        if against.trim().is_empty() {
            return Err(Error::other(
                "temporal extraction requires a comparison revision",
            ));
        }
        let project = project.canonicalize()?;
        let repo =
            PathBuf::from(query(&project, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
        let relative = project.strip_prefix(&repo).map_err(Error::other)?;
        let head = commit(&repo, "HEAD")?;
        let reference = commit(&repo, against)?;
        let base = query(&repo, &["merge-base", "--all", &head, &reference])
            .map_err(|e| Error::other(format!("no merge base for HEAD and {against:?}. Check out both histories in full before running temporal extraction. {e}")))?;
        if base.lines().count() != 1 {
            return Err(Error::other(format!(
                "expected one merge base for HEAD and {against:?}"
            )));
        }

        let scratch = Scratch::create(&repo)?;
        // A shared clone may silently fall back to copying only reachable objects
        // for a shallow source, losing the index's uncommitted blobs. Instead,
        // write trees to a private object database that reads the original objects.
        let scratch_repo = scratch.0.join("repository");
        let format = query(&repo, &["rev-parse", "--show-object-format"])?;
        checked(
            command(&repo)
                .args([
                    "init",
                    "--quiet",
                    "--template=",
                    &format!("--object-format={format}"),
                    "--",
                ])
                .arg(&scratch_repo),
        )?;
        let git_dir = scratch_repo.join(".git");
        let objects = query(
            &repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        if objects.contains(['\n', '\r']) {
            return Err(Error::other("Git object directory contains a line break"));
        }
        fs::write(
            git_dir.join("objects/info/alternates"),
            format!("{objects}\n"),
        )?;
        fs::create_dir_all(git_dir.join("info"))?;
        // The highest priority attributes disable *all* checkout byte rewriting,
        // including repository filters, even for files marked export-ignore.
        fs::write(
            git_dir.join("info/attributes"),
            b"* -text -crlf -eol -ident -filter -working-tree-encoding\n",
        )?;

        let index_tree = if staged {
            copy_index(&repo, &git_dir)?;
            // Reject unmerged entries and exclude intent-to-add placeholders. Read
            // the pinned tree back so skip-worktree bits cannot hide staged files.
            let tree = query(&scratch_repo, &["write-tree"])?;
            materialize(&scratch_repo, &tree, "candidate", relative)?;
            Some(tree)
        } else {
            None
        };
        materialize(&scratch_repo, &base, "previous", relative)?;
        let previous = project_path(&scratch.0.join("previous"), relative)?;
        let candidate = if staged {
            project_path(&scratch.0.join("candidate"), relative)?
        } else {
            project
        };
        Ok(Self {
            _scratch: scratch,
            base,
            candidate,
            previous,
            index_tree,
        })
    }

    pub fn base_commit(&self) -> &str {
        &self.base
    }

    pub fn candidate_tree(&self) -> Option<&str> {
        self.index_tree.as_deref()
    }

    /// Full candidate project, including the verifier, config and tolerances.
    pub fn candidate(&self) -> &Path {
        &self.candidate
    }

    /// The corresponding project can be absent on the previous side of an addition.
    pub fn previous(&self) -> &Path {
        &self.previous
    }
}

fn project_path(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    for part in relative.components() {
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_dir() => {
                return Err(Error::other(format!(
                    "snapshot project component is not a directory: {}",
                    path.display()
                )));
            }
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(path)
}

fn command(root: &Path) -> Command {
    let mut cmd = git(root);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.autocrlf=false",
        ]);
    cmd
}

fn checked(cmd: &mut Command) -> io::Result<Vec<u8>> {
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(Error::other(format!(
            "Git snapshot failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn query(root: &Path, args: &[&str]) -> io::Result<String> {
    let output = checked(command(root).args(args))?;
    let text = String::from_utf8(output).map_err(Error::other)?;
    Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

fn commit(repo: &Path, revision: &str) -> io::Result<String> {
    query(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )
    .map_err(|e| {
        Error::other(format!(
            "cannot resolve temporal revision {revision:?}. {e}"
        ))
    })
}

fn copy_index(repo: &Path, destination: &Path) -> io::Result<()> {
    let index = query(repo, &["rev-parse", "--git-path", "index"])?;
    fs::copy(repo.join(index), destination.join("index"))?;
    let shared = query(repo, &["rev-parse", "--shared-index-path"])?;
    if !shared.is_empty() {
        let source = repo.join(shared);
        let name = source
            .file_name()
            .ok_or_else(|| Error::other("invalid split index path"))?;
        fs::copy(&source, destination.join(name))?;
    }
    Ok(())
}

fn materialize(scratch_repo: &Path, tree: &str, name: &str, project: &Path) -> io::Result<()> {
    checked(command(scratch_repo).args(["read-tree", "--reset", tree]))?;
    // A gitlink has no blob in this repository. Treating it as an empty
    // directory would silently erase a subtree from the comparison.
    let mut files = command(scratch_repo);
    files.args(["--literal-pathspecs", "ls-files", "--stage", "-z", "--"]);
    if !project.as_os_str().is_empty() {
        files.arg(project);
    }
    let staged = checked(&mut files)?;
    if let Some(entry) = staged
        .split(|b| *b == 0)
        .find(|entry| entry.starts_with(b"160000 "))
    {
        return Err(Error::other(format!(
            "unsupported Git submodule in temporal snapshot: {}",
            String::from_utf8_lossy(entry)
        )));
    }
    let destination = scratch_repo.with_file_name(name);
    fs::create_dir(&destination)?;
    checked(command(scratch_repo).args([
        "checkout-index",
        "--all",
        "--ignore-skip-worktree-bits",
        &format!("--prefix=../{name}/"),
    ]))?;
    Ok(())
}

struct Scratch(PathBuf);

impl Scratch {
    fn create(repo: &Path) -> io::Result<Self> {
        let parent = std::env::temp_dir().canonicalize()?;
        if parent.starts_with(repo) {
            return Err(Error::other(
                "select a temporary directory outside the temporal project",
            ));
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for seq in 0..1024 {
            let dir = parent.join(format!("siv-temporal-{}-{seq}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(Error::other(
            "cannot allocate a private Git snapshot directory",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
