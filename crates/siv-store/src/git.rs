//! Run-local Git inventory and optional worktree fingerprints. File selection
//! stays with the normal target walk. A failed fingerprint probe means hashing bytes.
use std::collections::HashMap;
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

pub(crate) type Blobs = HashMap<PathBuf, String>;

pub(crate) fn tracked(root: &Path) -> std::io::Result<Vec<u8>> {
    let output = git(root)
        .args(["ls-files", "--cached", "-z", "--", "."])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(output.stdout)
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub blobs: Blobs,
    pub tracked: Option<Vec<u8>>,
}

/// Share the tracked inventory and optional clean IDs across a single run.
/// Overlap Git with program fingerprinting and target discovery.
#[derive(Default)]
pub(crate) struct Index {
    pending: Option<JoinHandle<Snapshot>>,
    snapshot: Snapshot,
}

impl Index {
    pub fn start(root: &Path) -> Self {
        let mut index = Self::default();
        if in_worktree(root) {
            let root = root.to_owned();
            index.pending = Builder::new().spawn(move || snapshot(&root)).ok();
        }
        index
    }

    pub fn snapshot(&mut self) -> &Snapshot {
        if let Some(job) = self.pending.take() {
            self.snapshot = job.join().unwrap_or_default();
        }
        &self.snapshot
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        // Preflight may fail before the first file is hashed.
        self.snapshot();
    }
}

fn snapshot(root: &Path) -> Snapshot {
    std::thread::scope(|scope| {
        let inventory = Builder::new().spawn_scoped(scope, || tracked(root)).ok();
        let config = Builder::new()
            .spawn_scoped(scope, || {
                git(root)
                    .args(["config", "--default", "false", "--get", "core.autocrlf"])
                    .output()
                    .is_ok_and(|out| {
                        out.status.success()
                            && out.stderr.is_empty()
                            && out.stdout.eq_ignore_ascii_case(b"false\n")
                    })
            })
            .ok();
        let clean = root.canonicalize().ok().and_then(|root| probe(&root));
        let reusable = config.is_some_and(|job| job.join().unwrap_or(false));
        Snapshot {
            blobs: clean.filter(|_| reusable).unwrap_or_default(),
            tracked: inventory.and_then(|job| job.join().ok()?.ok()),
        }
    })
}

fn probe(root: &Path) -> Option<Blobs> {
    // -c lists index entries. -m also emits a C record for unstaged
    // changes (including partially staged paths). -v exposes assume-unchanged.
    // Require every attribute capable of changing blob bytes to be unspecified.
    let output = git(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.ignoreStat=false",
            "-c",
            "core.trustctime=true",
            "-c",
            "core.checkStat=default",
            "ls-files",
            "--cached",
            "--modified",
            "--stage",
            "-v",
            "-z",
            "--",
            ":(attr:!text !eol !crlf !working-tree-encoding !ident !filter).",
        ])
        .output()
        .ok()?;
    if !output.status.success() || !output.stderr.is_empty() {
        return None;
    }
    parse(root, &output.stdout)
}

fn parse(root: &Path, bytes: &[u8]) -> Option<Blobs> {
    let mut blobs = HashMap::new();
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return None;
    }
    for record in bytes.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let Ok(line) = std::str::from_utf8(record) else {
            continue;
        };
        let (header, path) = line.split_once('\t')?;
        let mut fields = header.split(' ');
        let (tag, mode, oid, stage) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        if fields.next().is_some()
            || !matches!(oid.len(), 40 | 64)
            || !oid.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        if path.is_empty()
            || !Path::new(path)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        let path = root.join(path);
        // Git emits the cached entry first. Any subsequent record disqualifies
        // that path. Only ordinary stage-zero files are eligible.
        if tag == "H"
            && matches!(mode, "100644" | "100755")
            && stage == "0"
            && !oid.bytes().all(|b| b == b'0')
        {
            blobs.insert(path, format!("git-blob:{oid}"));
        } else {
            blobs.remove(&path);
        }
    }
    Some(blobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unique_clean_stage_zero_regular_files_are_eligible() {
        let root = Path::new("project");
        let sha1 = "a".repeat(40);
        let sha256 = "e".repeat(64);
        let records = format!(
            "H 100755 {sha256} 0\tsrc/with\tand\nspace.rs\0\
             H 100644 {sha1} 0\tdirty\0C 100644 {sha1} 0\tdirty\0\
             M 100644 {sha1} 2\tconflict\0M 100644 {sha1} 3\tconflict\0\
             H 120000 {sha1} 0\talias\0H 160000 {sha1} 0\tsubmodule\0"
        );
        let keys = parse(root, records.as_bytes()).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys[&root.join("src/with\tand\nspace.rs")],
            format!("git-blob:{sha256}")
        );
        assert!(parse(root, records.trim_end_matches('\0').as_bytes()).is_none());
        assert!(parse(root, b"H 100644 invalid 0\tbroken\0").is_none());
    }
}
