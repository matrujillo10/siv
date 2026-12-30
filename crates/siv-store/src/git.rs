//! Run-local Git inventory and optional worktree fingerprints. File selection
//! stays with the normal target walk. A failed fingerprint probe means hashing bytes.
use std::collections::{HashMap, HashSet};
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

/// Share Git observations across one preflight. The tracked inventory is
/// independent of the slower worktree check, which stats tracked files.
#[derive(Default)]
pub(crate) struct Index {
    pending_inventory: Option<JoinHandle<std::io::Result<Tracked>>>,
    inventory: Option<Tracked>,
    pending_blobs: Option<JoinHandle<Blobs>>,
    blobs: Blobs,
}

impl Index {
    pub fn start(root: &Path) -> Self {
        let mut index = Self::default();
        if in_worktree(root) {
            let source = root.to_owned();
            index.pending_blobs = Builder::new().spawn(move || clean_blobs(&source)).ok();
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

    /// Mandatory for per-file walks, even without reusable Git fingerprints.
    /// Retry synchronously if speculative loading failed.
    pub fn tracked(&mut self, root: &Path) -> std::io::Result<&Tracked> {
        self.finish_inventory();
        if self.inventory.is_none() {
            self.inventory = Some(tracked(root)?);
        }
        Ok(self.inventory.as_ref().unwrap())
    }

    /// A directory containing only untracked paths must hash the bytes anyway.
    /// In that case leave the probe running while the next extractor prepares.
    pub fn directory_blobs(&mut self, root: &Path, files: &[(PathBuf, String)]) -> &Blobs {
        if self
            .pending_blobs
            .as_ref()
            .is_some_and(|job| !job.is_finished())
        {
            self.finish_inventory();
            if let Some(tracked) = &self.inventory
                && files.iter().all(|(path, _)| {
                    path.strip_prefix(root)
                        .is_ok_and(|rel| !tracked.contains(rel))
                })
            {
                // Until joined, self.blobs is empty.
                return &self.blobs;
            }
        }
        self.blobs()
    }

    pub fn blobs(&mut self) -> &Blobs {
        if let Some(job) = self.pending_blobs.take() {
            self.blobs = job.join().unwrap_or_default();
        }
        &self.blobs
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        // Preflight may fail before the first file is hashed.
        self.finish_inventory();
        self.blobs();
    }
}

fn clean_blobs(root: &Path) -> Blobs {
    std::thread::scope(|scope| {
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
        clean.filter(|_| reusable).unwrap_or_default()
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
    fn untracked_directory_can_proceed_before_the_probe_completes() {
        let root = Path::new("project");
        let tracked = PathBuf::from("db/tracked.sql");
        let clean = root.join(&tracked);
        let (send, recv) = std::sync::mpsc::channel();
        let mut index = Index::default();
        index.pending_inventory = Some(std::thread::spawn(move || Ok(Tracked::from([tracked]))));
        let key = clean.clone();
        index.pending_blobs = Some(std::thread::spawn(move || {
            recv.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            Blobs::from([(key, "blob".to_string())])
        }));
        let files = [(root.join("db/untracked.sql"), String::new())];
        assert!(index.directory_blobs(root, &files).is_empty());
        assert!(index.pending_blobs.is_some());
        send.send(()).unwrap();
        let files = [(clean.clone(), String::new())];
        assert_eq!(index.directory_blobs(root, &files)[&clean], "blob");
        assert!(
            index
                .tracked(root)
                .unwrap()
                .contains(Path::new("db/tracked.sql"))
        );
    }

    #[test]
    fn failed_inventory_does_not_disable_directory_fingerprints() {
        let root = Path::new("project");
        let file = root.join("data");
        let mut index = Index::default();
        index.pending_inventory = Some(std::thread::spawn(|| {
            Err(std::io::Error::other("invalid path"))
        }));
        let key = file.clone();
        index.pending_blobs = Some(std::thread::spawn(move || {
            Blobs::from([(key, "blob".to_string())])
        }));
        let files = [(file.clone(), String::new())];
        assert_eq!(index.directory_blobs(root, &files)[&file], "blob");
    }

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
