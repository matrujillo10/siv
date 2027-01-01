//! Git supplies the reference tree and, in staged mode, the entire candidate tree.
//! Keep scratch state private to a run. SIV owns no history or checkout in the user's repo.

use crate::git::git;
use std::{
    fs,
    io::{self, Error, ErrorKind, Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// Keeps both project roots alive through discovery, hashing and extractor execution.
pub struct TemporalSnapshot {
    pinned: SnapshotCandidate,
    base: String,
    previous: PathBuf,
}

/// Pin before loading the verifier. In staged mode even the configured
/// comparison ref comes from the index. An ordinary staged run needs no base.
pub struct SnapshotCandidate {
    scratch: Scratch,
    repo: PathBuf,
    relative: PathBuf,
    candidate: PathBuf,
    index_tree: Option<String>,
}

impl SnapshotCandidate {
    pub fn staged(project: &Path) -> io::Result<Self> {
        Self::pin(project, true)
    }

    fn pin(project: &Path, staged: bool) -> io::Result<Self> {
        let project = project.canonicalize()?;
        let repo = git_path(checked(
            command(&project).args(["rev-parse", "--show-toplevel"]),
        )?)?
        .canonicalize()?;
        let relative = project
            .strip_prefix(&repo)
            .map_err(Error::other)?
            .to_owned();

        let scratch = Scratch::create(&repo)?;
        let index_tree = if staged {
            let scratch_repo = scratch.0.join("candidate");
            initialize(&repo, &scratch_repo, true)?;
            copy_index(&repo, &scratch_repo.join(".git"))?;
            // Reject unmerged entries and exclude intent-to-add placeholders. Read
            // the pinned tree back so skip-worktree bits cannot hide staged files.
            let tree = query(&scratch_repo, &["write-tree"])?;
            materialize(&scratch_repo, &tree, &relative)?;
            Some(tree)
        } else {
            None
        };

        let candidate = if staged {
            project_path(&scratch.0.join("candidate"), &relative)?
        } else {
            project
        };
        Ok(Self {
            scratch,
            repo,
            relative,
            candidate,
            index_tree,
        })
    }
    pub fn candidate(&self) -> &Path {
        &self.candidate
    }
    /// Root of the complete indexed checkout, including sibling packages.
    pub fn staged_repository(&self) -> Option<PathBuf> {
        self.index_tree
            .as_ref()
            .map(|_| self.scratch.0.join("candidate"))
    }
    pub fn candidate_tree(&self) -> Option<&str> {
        self.index_tree.as_deref()
    }

    pub fn compare(self, against: &str) -> io::Result<TemporalSnapshot> {
        let repo = &self.repo;
        if against.trim().is_empty() {
            return Err(Error::other(
                "temporal extraction requires a comparison revision",
            ));
        }
        let head = commit(repo, "HEAD")?;
        let reference = commit(repo, against)?;
        let base = query(repo, &["merge-base", "--all", &head, &reference])
            .map_err(|e| Error::other(format!("no merge base for HEAD and {against:?}. Check out both histories in full before running temporal extraction. {e}")))?;
        if base.lines().count() != 1 {
            return Err(Error::other(format!(
                "expected one merge base for HEAD and {against:?}"
            )));
        }

        let root = self.scratch.0.join("previous");
        initialize(repo, &root, self.index_tree.is_some())?;
        materialize(&root, &base, &self.relative)?;
        let previous = project_path(&root, &self.relative)?;
        Ok(TemporalSnapshot {
            pinned: self,
            base,
            previous,
        })
    }
}

fn initialize(repo: &Path, root: &Path, staged: bool) -> io::Result<()> {
    // A shared clone may silently fall back to copying only reachable objects
    // for a shallow source, losing the index's uncommitted blobs. Instead,
    // write trees to a private object database that reads the original objects.
    let format = query(repo, &["rev-parse", "--show-object-format"])?;
    let objects = git_path(checked(command(repo).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ]))?)?;
    let objects = objects.as_os_str().as_encoded_bytes();
    if objects.contains(&b'\n') || objects.contains(&b'\r') {
        return Err(Error::other("Git object directory contains a line break"));
    }
    // A private index per side preserves tracked-but-ignored files for the
    // normal discovery path, including when the project is a subdirectory.

    checked(
        command(repo)
            .args([
                "init",
                "--quiet",
                "--template=",
                &format!("--object-format={format}"),
                "--",
            ])
            .arg(root),
    )?;
    let git_dir = root.join(".git");
    fs::write(
        git_dir.join("objects/info/alternates"),
        [objects, b"\n"].concat(),
    )?;
    fs::create_dir_all(git_dir.join("info"))?;
    configure_checkout(repo, root, staged)
}

impl TemporalSnapshot {
    pub fn prepare(project: &Path, against: &str, staged: bool) -> io::Result<Self> {
        SnapshotCandidate::pin(project, staged)?.compare(against)
    }

    /// Check only paths selected for temporal extraction. Filters elsewhere
    /// are still disabled during checkout, but do not block unrelated inputs.
    pub fn validate_inputs(&self, current: &[PathBuf], previous: &[PathBuf]) -> io::Result<()> {
        if self.candidate_tree().is_some() {
            return Ok(());
        }
        check_attributes(self.candidate(), self.candidate(), current, None)?;
        let index = self.pinned.scratch.0.join("previous/.git/index");
        check_attributes(self.candidate(), &self.previous, previous, Some(&index))
    }

    pub fn base_commit(&self) -> &str {
        &self.base
    }

    pub fn candidate_tree(&self) -> Option<&str> {
        self.pinned.candidate_tree()
    }

    /// Full candidate project, including the verifier, config and tolerances.
    pub fn candidate(&self) -> &Path {
        self.pinned.candidate()
    }

    /// The corresponding project can be absent on the previous side of an addition.
    pub fn previous(&self) -> &Path {
        &self.previous
    }
}

fn configure_checkout(repo: &Path, root: &Path, staged: bool) -> io::Result<()> {
    let attributes = root.join(".git/info/attributes");
    if staged {
        return fs::write(
            attributes,
            b"* -text -crlf -eol -ident -filter -working-tree-encoding\n",
        );
    }
    // Recreate only Git's own text/ident transformations, never a producer's
    // filter process. Repository attributes come from the previous tree.
    for name in ["core.autocrlf", "core.eol", "core.attributesFile"] {
        let mut get = command(repo);
        get.arg("config");
        if name == "core.attributesFile" {
            get.arg("--path");
        }
        let result = get.args(["--get", name]).output()?;
        if result.status.code() == Some(1) {
            continue;
        }
        if !result.status.success() {
            return Err(Error::other(format!("cannot read {name}")));
        }
        let mut value = git_path(result.stdout)?;
        if name == "core.attributesFile" {
            value = repo.join(value);
        }
        checked(command(root).args(["config", "--local", name]).arg(value))?;
    }
    let path = git_path(checked(command(repo).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "info/attributes",
    ]))?)?;
    let mut attrs = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    attrs.extend_from_slice(b"\n* -filter -working-tree-encoding\n");
    fs::write(attributes, attrs)
}

fn check_attributes(
    project: &Path,
    root: &Path,
    files: &[PathBuf],
    index: Option<&Path>,
) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    // Read the previous attributes through the pinned index with the original
    // repository's info/attributes, before the private checkout's overrides.
    // A single NUL-delimited request preserves native path bytes and avoids
    // argv limits even for large targets. The input lives in private scratch.
    let scratch = Scratch::create(project)?;
    let mut request = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(scratch.0.join("paths"))?;
    {
        let mut writer = io::BufWriter::new(&mut request);
        for file in files {
            let path = file.strip_prefix(root).map_err(Error::other)?;
            writer.write_all(path.as_os_str().as_encoded_bytes())?;
            writer.write_all(&[0])?;
        }
        writer.flush()?;
    }
    request.rewind()?;
    let mut cmd = command(project);
    cmd.arg("check-attr");
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index).arg("--cached");
    }
    let output = checked(
        cmd.args(["-z", "--stdin", "filter", "working-tree-encoding"])
            .stdin(request),
    )?;
    let mut records = output.split(|b| *b == 0);
    for _ in 0..files.len() * 2 {
        let (Some(path), Some(key), Some(value)) = (records.next(), records.next(), records.next())
        else {
            return Err(Error::other("incomplete Git attribute response"));
        };
        if !matches!(value, b"unspecified" | b"unset") {
            return Err(Error::other(format!(
                "unsupported Git {} conversion on '{}'. Compare stored bytes with --staged instead",
                String::from_utf8_lossy(key),
                String::from_utf8_lossy(path)
            )));
        }
    }
    Ok(())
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
            "core.symlinks=true",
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

/// Git prints a native path with one trailing newline. Strip the separator
/// without trimming whitespace or replacing bytes in a repository name.
fn git_path(mut bytes: Vec<u8>) -> io::Result<PathBuf> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::ffi::OsString::from_vec(bytes).into())
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(Error::other)
    }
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
    // Git hooks for a partial commit use a temporary index. Honor it only
    // for its own worktree, even when another worktree shares the object DB.
    let git_dir = git_path(checked(
        command(repo).args(["rev-parse", "--absolute-git-dir"]),
    )?)?;
    let mut index = git_dir.join("index");
    if let Some(hook_index) = std::env::var_os("GIT_INDEX_FILE") {
        let cwd = std::env::current_dir()?;
        let caller = || {
            let mut cmd = command(&cwd);
            for key in ["GIT_DIR", "GIT_WORK_TREE"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            cmd
        };
        let owner = caller()
            .args(["rev-parse", "--absolute-git-dir"])
            .output()?;
        if owner.status.success() {
            let owner = git_path(owner.stdout)?;
            if owner.canonicalize()? == git_dir.canonicalize()? {
                // Normal discovery resolves a relative index at the worktree
                // root. An explicit GIT_DIR can change that base, so ask Git
                // in the caller's context rather than joining either directory.
                index = git_path(checked(caller().env("GIT_INDEX_FILE", hook_index).args([
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "index",
                ]))?)?;
            }
        } else if cwd.starts_with(repo) {
            return Err(Error::other(
                "cannot identify the worktree for GIT_INDEX_FILE",
            ));
        }
    }
    fs::copy(&index, destination.join("index"))?;
    copy_shared_index(repo, destination)
}

fn copy_shared_index(repo: &Path, destination: &Path) -> io::Result<()> {
    // Query the copied index against the source object store. The live
    // index may already refer to another shared-index generation.
    let shared = git_path(checked(
        command(repo)
            .env("GIT_INDEX_FILE", destination.join("index"))
            .args(["rev-parse", "--shared-index-path"]),
    )?)?;
    if !shared.as_os_str().is_empty() {
        let source = repo.join(shared);
        let name = source
            .file_name()
            .ok_or_else(|| Error::other("invalid split index path"))?;
        fs::copy(&source, destination.join(name))?;
    }
    Ok(())
}

fn materialize(scratch_repo: &Path, tree: &str, project: &Path) -> io::Result<()> {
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
    checked(command(scratch_repo).args([
        "checkout-index",
        "--all",
        "--ignore-skip-worktree-bits",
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

#[test]
fn pinned_split_index_survives_a_live_index_replacement() {
    let root = Scratch::create(Path::new("repo")).unwrap();
    let repo = root.0.join("repo");
    fs::create_dir(&repo).unwrap();
    checked(command(&repo).args(["init", "--quiet", "--template="])).unwrap();
    fs::write(repo.join("a"), "file").unwrap();
    checked(command(&repo).args(["add", "a"])).unwrap();
    checked(command(&repo).args(["update-index", "--split-index"])).unwrap();
    let linked = query(&repo, &["rev-parse", "--shared-index-path"]).unwrap();
    assert!(!linked.is_empty());
    fs::copy(repo.join(".git/index"), root.0.join("index")).unwrap();
    checked(command(&repo).args(["update-index", "--no-split-index"])).unwrap();
    assert!(
        query(&repo, &["rev-parse", "--shared-index-path"])
            .unwrap()
            .is_empty()
    );
    copy_shared_index(&repo, &root.0).unwrap();
    let filename = Path::new(&linked).file_name().unwrap();
    assert_eq!(
        fs::read(root.0.join(filename)).unwrap(),
        fs::read(repo.join(&linked)).unwrap()
    );
}
