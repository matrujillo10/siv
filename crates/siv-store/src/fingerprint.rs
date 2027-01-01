use crate::error::{Result, StoreError};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

/// Computes a deterministic SHA-256 fingerprint over a package directory (excluding test fixtures,
/// virtualenvs, and build caches) plus `extra_files` (e.g. a script referenced from a manifest
/// `command`, or a compiled module living in an otherwise excluded directory).
///
/// Shared by extractor cache invalidation (ADR-012) and Back-end L2 certification artifacts
/// (ADR-007): editing any package source or helper file changes the fingerprint.
/// Paths are hashed relative to `dir` (lexically), so the fingerprint does not depend on where the
/// package is checked out.
pub fn fingerprint_package_dir(dir: &Path, extra_files: &[PathBuf]) -> Result<String> {
    let mut files = Vec::new();
    collect_fingerprint_files(dir, &mut files)?;
    files.extend(extra_files.iter().filter(|f| f.is_file()).cloned());
    // Moving an indexed package from one side of a PATH executable to
    // the other must not change the order of the hashed file names.
    files.sort_by(|a, b| {
        b.starts_with(dir)
            .cmp(&a.starts_with(dir))
            .then_with(|| a.cmp(b))
    });
    files.dedup();
    let mut hasher = Sha256::new();
    for f in files {
        let rel = f
            .strip_prefix(dir)
            .unwrap_or(&f)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.ends_with(".pyc") {
            continue;
        }
        let bytes = fs::read(&f).map_err(|source| StoreError::Io {
            path: f.clone(),
            source,
        })?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn collect_fingerprint_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if !path.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && (matches!(
                name,
                ".venv"
                    | "venv"
                    | "__pycache__"
                    | "node_modules"
                    | ".git"
                    | "target"
                    | "l2"
                    | ".siv"
                    | ".pytest_cache"
                    | ".mypy_cache"
                    | ".ruff_cache"
                    | "build"
                    | "dist"
            ) || name.ends_with(".egg-info"))
        {
            continue;
        }
        if p.is_dir() {
            collect_fingerprint_files(&p, out)?;
        } else if p.is_file() {
            out.push(p);
        }
    }
    Ok(())
}

/// Include explicit external files and directories by logical path, including lockfiles.
pub fn dependency_fingerprint(root: &Path, dependencies: &[String]) -> Result<String> {
    fn visit(
        path: &Path,
        name: &Path,
        hash: &mut Sha256,
        parents: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let io = |source| StoreError::Io {
            path: path.into(),
            source,
        };
        let real = path.canonicalize().map_err(io)?;
        if parents.contains(&real) {
            return Err(io(std::io::Error::other("cycle in declared dependency")));
        }
        hash.update(name.to_string_lossy().as_bytes());
        if real.is_dir() {
            hash.update(b"\0directory\0");
            let mut entries = fs::read_dir(&real)
                .map_err(io)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(io)?;
            entries.sort();
            parents.push(real);
            for entry in entries {
                if entry != ".git" && entry != ".siv" {
                    visit(&path.join(&entry), &name.join(&entry), hash, parents)?;
                }
            }
            parents.pop();
        } else {
            hash.update(b"\0file\0");
            hash.update(Sha256::digest(fs::read(&real).map_err(io)?));
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    for dep in dependencies {
        if dep.trim().is_empty() || Path::new(dep).is_absolute() {
            return Err(StoreError::Io {
                path: dep.into(),
                source: std::io::Error::other("expected a nonempty relative extractor dependency"),
            });
        }
        visit(&root.join(dep), Path::new(dep), &mut hash, &mut Vec::new())?;
    }
    Ok(hex_encode(&hash.finalize()))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_package_across_external_program_does_not_change_key() {
        let d = tmp("program-order");
        let tool = d.join("middle");
        fs::write(&tool, "checker").unwrap();
        let key = |name: &str| {
            let pkg = d.join(name);
            fs::create_dir_all(&pkg).unwrap();
            fs::write(pkg.join("entry.py"), "verify").unwrap();
            fingerprint_package_dir(&pkg, std::slice::from_ref(&tool)).unwrap()
        };
        assert_eq!(key("first"), key("z-last"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fingerprint_hex_matches_the_existing_cache_format() {
        let bytes: Vec<u8> = (0..=255).collect();
        let expected: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex_encode(&bytes), expected);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("siv_fp_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn fingerprint_is_deterministic_location_independent_and_content_sensitive() {
        let a = tmp("a");
        let b = tmp("b");
        for d in [&a, &b] {
            fs::create_dir_all(d.join("sub")).unwrap();
            fs::write(d.join("x.toml"), "id = 1").unwrap();
            fs::write(d.join("sub/y.py"), "print(1)").unwrap();
            fs::create_dir_all(d.join("target")).unwrap();
            fs::write(d.join("target/ignored.bin"), "noise").unwrap();
        }
        let fa = fingerprint_package_dir(&a, &[]).unwrap();
        assert_eq!(fa, fingerprint_package_dir(&a, &[]).unwrap());
        assert_eq!(fa, fingerprint_package_dir(&b, &[]).unwrap());

        fs::write(b.join("target/ignored.bin"), "other noise").unwrap();
        assert_eq!(fa, fingerprint_package_dir(&b, &[]).unwrap());

        fs::write(b.join("sub/y.py"), "print(2)").unwrap();
        assert_ne!(fa, fingerprint_package_dir(&b, &[]).unwrap());

        // Files in excluded directories can still be pulled in explicitly.
        let before = fingerprint_package_dir(&a, &[]).unwrap();
        let with_extra = fingerprint_package_dir(&a, &[a.join("target/ignored.bin")]).unwrap();
        assert_ne!(before, with_extra);

        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
