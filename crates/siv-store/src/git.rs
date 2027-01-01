//! Run-local Git inventory for discovering tracked files, including ignored paths.
//! Git's normalized index contents cannot identify the bytes seen by an extractor.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::{Builder, JoinHandle};

pub(crate) fn in_worktree(root: &Path) -> bool {
    root.ancestors()
        .any(|d| d.join(".git/HEAD").is_file() || d.join(".git").is_file())
}

pub(crate) fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root);
    // Hooks can inherit another project's index, worktree or object store.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(name);
        }
    }
    cmd
}

type Tracked = HashSet<PathBuf>;

fn tracked(root: &Path) -> std::io::Result<Tracked> {
    let output = git(root)
        .args(["ls-files", "--cached", "-z", "--", "."])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let mut paths = Tracked::new();
    for raw in output.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        #[cfg(unix)]
        let rel = {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(raw))
        };
        #[cfg(not(unix))]
        let rel = PathBuf::from(std::str::from_utf8(raw).map_err(std::io::Error::other)?);
        paths.insert(rel);
    }
    Ok(paths)
}

/// Share the tracked inventory across one preflight.
#[derive(Default)]
pub(crate) struct Index {
    pending_inventory: Option<JoinHandle<std::io::Result<Tracked>>>,
    inventory: Option<Tracked>,
}

impl Index {
    pub fn start(root: &Path) -> Self {
        let mut index = Self::default();
        if in_worktree(root) {
            let source = root.to_owned();
            index.pending_inventory = Builder::new().spawn(move || tracked(&source)).ok();
        }
        index
    }

    fn finish_inventory(&mut self) {
        if let Some(job) = self.pending_inventory.take() {
            self.inventory = job.join().ok().and_then(Result::ok);
        }
    }

    /// Mandatory for per-file walks in a Git worktree.
    /// Retry synchronously if speculative loading failed.
    pub fn tracked(&mut self, root: &Path) -> std::io::Result<&Tracked> {
        self.finish_inventory();
        if self.inventory.is_none() {
            self.inventory = Some(tracked(root)?);
        }
        Ok(self.inventory.as_ref().unwrap())
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        self.finish_inventory();
    }
}
