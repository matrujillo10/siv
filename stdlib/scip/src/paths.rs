//! Path handling: mapping SCIP document paths into the project and checking the index's
//! declared `project_root`.

use percent_encoding::percent_decode_str;
use siv_extractor_sdk::Payload;
use std::path::{Component, Path, PathBuf};

/// Normalizes a project-relative path option such as `source_root`: `/` separators, `.` and
/// empty segments dropped, `..` and absolute paths rejected. `""` is the project root.
pub fn normalize_project_dir(raw: &str) -> Result<String, String> {
    if raw.contains('\\') {
        return Err(format!("{raw:?} must use `/` separators"));
    }
    if raw.starts_with('/') || has_drive_prefix(raw) {
        return Err(format!("{raw:?} must be relative to the project root"));
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(format!("{raw:?} must not contain `..`")),
            s => parts.push(s),
        }
    }
    Ok(parts.join("/"))
}

fn has_drive_prefix(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Maps `Document.relative_path` (relative to the index's root) to a project-relative,
/// `/`-separated path under `base` (itself project-relative, `""` for the project root).
/// A document path that is empty, absolute, uses `\`, or contains `..` does not name a file
/// inside the indexed root and is an error.
pub fn map_document_path(base: &str, doc_path: &str) -> Result<String, String> {
    if doc_path.is_empty() {
        return Err("has an empty relative_path".to_string());
    }
    if doc_path.contains('\\') {
        return Err(format!(
            "relative_path {doc_path:?} uses `\\`; SCIP paths use `/`"
        ));
    }
    if doc_path.starts_with('/') || has_drive_prefix(doc_path) {
        return Err(format!(
            "relative_path {doc_path:?} is absolute, so it points outside the project root"
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in doc_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "relative_path {doc_path:?} contains `..`, so it can point outside the \
                     project root"
                ));
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(format!("relative_path {doc_path:?} names no file"));
    }
    let tail = parts.join("/");
    Ok(if base.is_empty() {
        tail
    } else {
        format!("{base}/{tail}")
    })
}

/// True when `path` is `scope` or below it (`scope == ""` is the whole project).
pub fn within_scope(path: &str, scope: &str) -> bool {
    scope.is_empty()
        || path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The project-relative, `/`-separated directory of `dir` (`""` for the project root itself).
pub fn project_relative_dir(payload: &Payload, dir: &Path) -> Result<String, String> {
    if dir
        .strip_prefix(&payload.project_root)
        .is_ok_and(|rel| rel.components().all(|c| c == Component::CurDir))
    {
        return Ok(String::new());
    }
    payload.rel_path(dir).map_err(|e| e.message)
}

/// Decodes a `file://` URI (`Metadata.project_root`) into a filesystem path.
pub fn file_uri_to_path(uri: &str) -> Result<PathBuf, String> {
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| format!("{uri:?} is not a file:// URI"))?;
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(i) if matches!(&rest[..i], "" | "localhost") => &rest[i..],
        _ => return Err(format!("{uri:?} names a remote host")),
    };
    let decoded = percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| format!("{uri:?} is not valid UTF-8 once decoded"))?;
    Ok(lexical(Path::new(decoded.as_ref())))
}

/// Removes `.` and trailing separators lexically (no filesystem access).
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical(path))
}

/// Checks the index's declared root against the project: an index that was produced on this
/// checkout must have been produced at `base_abs`, and one produced above the project root
/// cannot have its document paths mapped inside the project. A root elsewhere on disk (the CI
/// machine that built the index) cannot be verified and is accepted; document paths are then
/// taken relative to `base_abs`.
pub fn check_declared_root(
    declared: &str,
    project_root: &Path,
    base_abs: &Path,
) -> Result<(), String> {
    if declared.is_empty() {
        return Ok(());
    }
    let root = file_uri_to_path(declared).map_err(|e| format!("metadata.project_root {e}"))?;
    let root = canonical_or_lexical(&root);
    let base = canonical_or_lexical(base_abs);
    let project = canonical_or_lexical(project_root);
    if root == base {
        return Ok(());
    }
    if root.starts_with(&project) {
        return Err(format!(
            "metadata.project_root {declared} was indexed at a different directory of this \
             project than the one document paths are resolved against ({}); put the index in \
             the directory it was generated in, or set `source_root`",
            base.display()
        ));
    }
    if project.starts_with(&root) {
        return Err(format!(
            "metadata.project_root {declared} is an ancestor of the project root {}: the \
             document paths are relative to a directory outside the project",
            project.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_document_paths_under_the_base() {
        assert_eq!(map_document_path("", "a/b.py").unwrap(), "a/b.py");
        assert_eq!(map_document_path("svc", "./a//b.py").unwrap(), "svc/a/b.py");
        for bad in [
            "",
            "/etc/passwd",
            "../x.py",
            "a/../../x.py",
            "a\\b.py",
            "C:/x.py",
            ".",
        ] {
            assert!(map_document_path("svc", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn scope_containment_is_component_wise() {
        assert!(within_scope("a/b.py", ""));
        assert!(within_scope("a/b.py", "a"));
        assert!(within_scope("a", "a"));
        assert!(!within_scope("ab/c.py", "a"));
    }

    #[test]
    fn normalizes_project_dirs() {
        assert_eq!(normalize_project_dir("./svc//api/").unwrap(), "svc/api");
        assert_eq!(normalize_project_dir(".").unwrap(), "");
        for bad in ["../x", "/abs", "a\\b", "C:/x"] {
            assert!(normalize_project_dir(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file_uris_decode() {
        assert_eq!(
            file_uri_to_path("file:///tmp/my%20proj/").unwrap(),
            PathBuf::from("/tmp/my proj")
        );
        assert!(file_uri_to_path("https://x/y").is_err());
        assert!(file_uri_to_path("file://host/y").is_err());
        assert!(file_uri_to_path("file://localhost/y").is_ok());
    }

    #[test]
    fn declared_root_checks() {
        let proj = Path::new("/work/proj");
        let base = Path::new("/work/proj/svc");
        // CI machine: unverifiable, accepted.
        assert!(check_declared_root("file:///home/runner/x", proj, base).is_ok());
        assert!(check_declared_root("", proj, base).is_ok());
        assert!(check_declared_root("file:///work/proj/svc", proj, base).is_ok());
        let e = check_declared_root("file:///work/proj", proj, base).unwrap_err();
        assert!(e.contains("different directory"), "{e}");
        let e = check_declared_root("file:///work", proj, base).unwrap_err();
        assert!(e.contains("ancestor"), "{e}");
        assert!(check_declared_root("http://x", proj, base).is_err());
    }

    #[test]
    fn project_relative_dir_reuses_rel_path_and_allows_root() {
        let payload = Payload {
            project_root: PathBuf::from("/work/proj"),
            cache_scope: siv_extractor_sdk::CacheScope::Directory,
            options: serde_json::Map::new(),
            targets: Vec::new(),
        };
        assert_eq!(
            project_relative_dir(&payload, Path::new("/work/proj")).unwrap(),
            ""
        );
        assert_eq!(
            project_relative_dir(&payload, Path::new("/work/proj/.")).unwrap(),
            ""
        );
        assert_eq!(
            project_relative_dir(&payload, Path::new("/work/proj/svc")).unwrap(),
            "svc"
        );
        assert!(project_relative_dir(&payload, Path::new("/other/svc")).is_err());
        assert!(project_relative_dir(&payload, Path::new("/work/proj/a/..")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn declared_root_matches_through_symlinks() {
        use std::os::unix::fs::symlink;
        let base_tmp =
            std::env::temp_dir().join(format!("siv-scip-paths-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base_tmp);
        let real = base_tmp.join("real");
        let svc = real.join("svc");
        std::fs::create_dir_all(&svc).unwrap();
        let link = base_tmp.join("link");
        symlink(&real, &link).unwrap();

        let uri = format!("file://{}", link.join("svc").display());
        assert!(check_declared_root(&uri, &real, &svc).is_ok());

        let wrong_uri = format!("file://{}", link.display());
        let err = check_declared_root(&wrong_uri, &real, &svc).unwrap_err();
        assert!(err.contains("different directory"), "{err}");

        let _ = std::fs::remove_dir_all(&base_tmp);
    }
}
