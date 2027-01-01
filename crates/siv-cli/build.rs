//! Embed the source checkout revision if available. A packaged crate can be
//! unpacked inside an unrelated repository, so never search above our workspace.
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir("../..")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if !Path::new("../../.git").exists() {
        return;
    }
    // Track detached HEAD and symbolic refs, including linked worktrees.
    let watch = |name: &str| {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    };
    watch("HEAD");
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watch(&branch);
        watch("packed-refs");
    }
    if let Some(revision) = git(&["rev-parse", "--verify", "HEAD"])
        && matches!(revision.len(), 40 | 64)
        && revision.bytes().all(|c| c.is_ascii_hexdigit())
    {
        println!("cargo:rustc-env=SIV_BUILD_REVISION={revision}");
        println!(
            "cargo:rustc-env=SIV_LONG_VERSION={} ({revision})",
            env!("CARGO_PKG_VERSION")
        );
    }
}
