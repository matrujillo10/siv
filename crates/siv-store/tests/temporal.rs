use siv_store::TemporalSnapshot;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("snapshot-{label}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let r = Self(path);
        r.git(&["init", "-q", "-b", "main"]);
        r.file("module/a file", "common");
        r.file("module/siv/ruleset.siv", "protect");
        r.commit();
        r
    }

    fn git(&self, args: &[&str]) -> String {
        let mut command = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        let result = command
            .current_dir(&self.0)
            .args([
                "-c",
                "user.name=SIV",
                "-c",
                "user.email=ci@example.org",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim_end().into()
    }
    fn file(&self, name: &str, bytes: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "snapshot"]);
    }
    fn project(&self) -> PathBuf {
        self.0.join("module")
    }
}

#[test]
fn branch_and_commit_use_the_same_base_with_a_detached_head() {
    let repo = Repo::new("base");
    let common = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["branch", "topic"]);
    repo.file("module/a file", "upstream");
    repo.commit();
    let target = repo.git(&["rev-parse", "main"]);
    repo.git(&["switch", "-q", "topic"]);
    repo.file("module/a file", "topic");
    repo.commit();
    repo.git(&["checkout", "-q", "--detach", "HEAD"]);
    repo.file("module/a file", "dirty");
    repo.file("module/untracked", "local");
    for reference in ["main", &target] {
        let s = TemporalSnapshot::prepare(&repo.project(), reference, false).unwrap();
        assert_eq!(s.base_commit(), common);
        assert_eq!(s.candidate_tree(), None);
        assert_eq!(s.candidate(), repo.project());
        assert_eq!(fs::read(s.previous().join("a file")).unwrap(), b"common");
        assert_eq!(fs::read(s.candidate().join("a file")).unwrap(), b"dirty");
        assert!(s.candidate().join("untracked").is_file());
        assert!(!s.previous().join("untracked").exists());
    }
}

#[test]
fn staged_is_pinned_before_unstaged_edits_including_verifier_changes() {
    let repo = Repo::new("staged");
    repo.file("module/siv/ruleset.siv", "index policy");
    repo.file("module/siv/exceptions.siv", "index exception");
    repo.file("module/siv/baselines/a.json", "index debt");
    repo.file("module/addition", "index bytes");
    repo.git(&["mv", "module/a file", "module/renamed"]);
    repo.git(&["add", "."]);
    repo.file("module/a file", "resurrected locally");
    repo.file("module/renamed", "unstaged rename contents");
    repo.file("module/siv/ruleset.siv", "unstaged policy");
    repo.file("module/untracked", "local");
    repo.file("module/intent", "pending");
    repo.git(&["add", "-N", "module/intent"]);
    let before = repo.git(&["status", "--porcelain"]);
    let index = fs::read(repo.0.join(".git/index")).unwrap();
    let worktrees = repo.git(&["worktree", "list", "--porcelain"]);
    let objects = repo.git(&["count-objects", "-v"]);
    let staged = TemporalSnapshot::prepare(&repo.project(), "HEAD", true).unwrap();
    let root = staged.candidate().to_path_buf();
    assert!(staged.candidate_tree().is_some());
    assert_eq!(
        fs::read(staged.previous().join("a file")).unwrap(),
        b"common"
    );
    assert!(!staged.previous().join("addition").exists());
    assert!(!staged.previous().join("renamed").exists());
    for (path, bytes) in [
        ("renamed", "common"),
        ("addition", "index bytes"),
        ("siv/ruleset.siv", "index policy"),
        ("siv/exceptions.siv", "index exception"),
        ("siv/baselines/a.json", "index debt"),
    ] {
        assert_eq!(fs::read(root.join(path)).unwrap(), bytes.as_bytes());
    }
    for absent in ["a file", "untracked", "intent"] {
        assert!(!root.join(absent).exists());
    }
    assert_eq!(index, fs::read(repo.0.join(".git/index")).unwrap());
    assert_eq!(before, repo.git(&["status", "--porcelain"]));
    assert_eq!(worktrees, repo.git(&["worktree", "list", "--porcelain"]));
    assert_eq!(objects, repo.git(&["count-objects", "-v"]));
    repo.file("module/addition", "later index bytes");
    repo.git(&["add", "module/addition"]);
    assert_eq!(fs::read(root.join("addition")).unwrap(), b"index bytes");
    drop(staged);
    assert!(!root.exists());
}

#[test]
fn checkout_reads_stored_bytes_even_with_export_and_checkout_attributes() {
    let repo = Repo::new("bytes");
    repo.file(
        ".gitattributes",
        "*.txt text eol=crlf ident export-ignore\n*.raw -text\n",
    );
    repo.file("module/deep/tab name.txt", "first\n$Id$\n");
    repo.file("module/raw.raw", "CRLF\r\n");
    repo.commit();
    repo.file("module/deep/tab name.txt", "second\n$Id$\n");
    repo.git(&["add", "."]);
    repo.file("module/deep/tab name.txt", "unstaged");
    let s = TemporalSnapshot::prepare(&repo.project(), "HEAD", true).unwrap();
    for (root, content) in [(s.previous(), "first"), (s.candidate(), "second")] {
        assert_eq!(
            fs::read(root.join("deep/tab name.txt")).unwrap(),
            format!("{content}\n$Id$\n").as_bytes()
        );
        assert_eq!(fs::read(root.join("raw.raw")).unwrap(), b"CRLF\r\n");
    }
}

#[test]
fn missing_revisions_and_missing_history_are_errors() {
    let repo = Repo::new("shallow");
    for reference in ["", "missing", "--all"] {
        assert!(TemporalSnapshot::prepare(&repo.project(), reference, false).is_err());
    }
    repo.git(&["branch", "topic"]);
    repo.file("module/a file", "upstream");
    repo.commit();
    repo.git(&["switch", "-q", "topic"]);
    repo.file("module/a file", "topic");
    repo.commit();
    repo.git(&[
        "clone",
        "--no-local",
        "--depth=1",
        "--no-single-branch",
        ".",
        "copy",
    ]);
    let result = TemporalSnapshot::prepare(&repo.0.join("copy/module"), "origin/main", true);
    assert!(result.err().unwrap().to_string().contains("no merge base"));
}

#[test]
fn split_index_keeps_pinned_deletions_and_unchanged_files() {
    let repo = Repo::new("split");
    repo.git(&["update-index", "--split-index"]);
    repo.git(&["rm", "--quiet", "module/a file"]);
    repo.file("module/a file", "unstaged copy");
    repo.file("module/new file", "staged bytes");
    repo.git(&["add", "module/new file"]);
    repo.git(&["update-index", "--split-index"]);
    let s = TemporalSnapshot::prepare(&repo.project(), "main", true).unwrap();
    assert!(!s.candidate().join("a file").exists());
    assert_eq!(
        fs::read(s.candidate().join("new file")).unwrap(),
        b"staged bytes"
    );
    assert_eq!(
        fs::read(s.candidate().join("siv/ruleset.siv")).unwrap(),
        b"protect"
    );
}

#[test]
fn an_unmerged_index_cannot_be_certified_as_a_candidate_tree() {
    let repo = Repo::new("conflict");
    repo.git(&["branch", "topic"]);
    repo.file("module/a file", "main");
    repo.commit();
    let main = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "topic"]);
    repo.file("module/a file", "topic");
    repo.commit();
    repo.git(&["read-tree", "-m", "HEAD~1", "HEAD", &main]);
    let conflict = repo.git(&["ls-files", "--unmerged"]);
    assert!(!conflict.is_empty());
    assert!(TemporalSnapshot::prepare(&repo.project(), "main", true).is_err());
    assert_eq!(conflict, repo.git(&["ls-files", "--unmerged"]));
}

#[cfg(unix)]
#[test]
fn preserves_filesystem_paths_and_executable_mode_without_parsing_line_lists() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let repo = Repo::new("paths");
    let name = std::ffi::OsStr::from_bytes(b"line\nbreak\tand-\xff");
    fs::write(repo.project().join(name), [0, 1, 255]).unwrap();
    let script = repo.project().join("script");
    fs::write(&script, "example").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink("script", repo.project().join("link")).unwrap();
    repo.commit();
    let s = TemporalSnapshot::prepare(&repo.project(), "main", true).unwrap();
    for root in [s.previous(), s.candidate()] {
        assert_eq!(fs::read(root.join(name)).unwrap(), [0, 1, 255]);
        assert_eq!(
            fs::read_link(root.join("link")).unwrap(),
            PathBuf::from("script")
        );
        assert_ne!(
            fs::metadata(root.join("script"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
    }
}

#[test]
fn unavailable_gitlinks_fail_inside_the_project_only() {
    let repo = Repo::new("submodule");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},outside/link"),
    ]);
    let s = TemporalSnapshot::prepare(&repo.project(), "main", true).unwrap();
    assert_eq!(fs::read(s.candidate().join("a file")).unwrap(), b"common");
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},module/inside"),
    ]);
    let result = TemporalSnapshot::prepare(&repo.project(), "main", true);
    let diagnostic = result.err().unwrap().to_string();
    assert!(
        diagnostic.contains("submodule") && diagnostic.contains("module/inside"),
        "{diagnostic}"
    );
}

#[test]
fn available_shallow_base_and_uncommitted_index_blobs_are_both_readable() {
    let repo = Repo::new("shallow-staged");
    repo.git(&["clone", "--no-local", "--depth=1", ".", "copy"]);
    repo.file("copy/module/a file", "staged only");
    repo.git(&["-C", "copy", "add", "module/a file"]);
    repo.file("copy/module/a file", "unstaged");
    let s = TemporalSnapshot::prepare(&repo.0.join("copy/module"), "HEAD", true).unwrap();
    assert_eq!(fs::read(s.previous().join("a file")).unwrap(), b"common");
    assert_eq!(
        fs::read(s.candidate().join("a file")).unwrap(),
        b"staged only"
    );
}

#[test]
fn staged_honors_only_the_calling_worktrees_alternate_index() {
    // A child process lets us exercise Git hook environments without changing
    // the environment of concurrently running tests.
    if let Some(project) = std::env::var_os("SIV_SNAPSHOT_TEST_PROJECT") {
        let expected = std::env::var("SIV_SNAPSHOT_TEST_EXPECTED").unwrap();
        let snapshot = TemporalSnapshot::prepare(&PathBuf::from(project), "HEAD", true);
        if expected == "missing" {
            assert!(snapshot.is_err());
        } else {
            let actual = fs::read(snapshot.unwrap().candidate().join("a file")).unwrap();
            assert_eq!(actual, expected.as_bytes());
        }
        return;
    }

    let repo = Repo::new("hook");
    repo.file("module/a file", "partial");
    repo.git(&["add", "module/a file"]);
    repo.git(&["update-index", "--split-index"]);
    let index = repo.0.join(".git/next index");
    let alternate = fs::read(repo.0.join(".git/index")).unwrap();
    fs::write(&index, &alternate).unwrap();
    repo.git(&["update-index", "--no-split-index"]);
    repo.file("module/a file", "normal");
    repo.git(&["add", "module/a file"]);
    repo.file("module/a file", "unstaged");
    repo.git(&["worktree", "add", "--quiet", "--detach", "second", "HEAD"]);
    let original = fs::read(repo.0.join(".git/index")).unwrap();

    let child = |cwd: &Path, root: &Path, path: &Path, expected: &str, env: &[(&str, &str)]| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        let output = cmd
            .current_dir(cwd)
            .envs(env.iter().copied())
            .arg("staged_honors_only_the_calling_worktrees_alternate_index")
            .env("SIV_SNAPSHOT_TEST_PROJECT", root)
            .env("SIV_SNAPSHOT_TEST_EXPECTED", expected)
            .env("GIT_INDEX_FILE", path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    };
    let project = repo.project();
    let linked = repo.0.join("second/module");
    child(&repo.0, &project, &index, "partial", &[]);
    child(
        &repo.0,
        &project,
        index.strip_prefix(&repo.0).unwrap(),
        "partial",
        &[],
    );
    child(&repo.0, &linked, &index, "common", &[]);
    child(
        &repo.0,
        &project,
        &repo.0.join(".git/missing"),
        "missing",
        &[],
    );

    // A stale index in the caller's directory must not mask a partial
    // commit. Git resolves relative names from the discovered worktree.
    let name = Path::new("other-index");
    fs::write(repo.0.join(name), &alternate).unwrap();
    fs::write(project.join(name), &original).unwrap();
    child(&project, &project, name, "partial", &[]);
    child(&project, &project, &index, "partial", &[]);
    // An explicit GIT_DIR changes how Git resolves a relative index.
    child(
        &project,
        &project,
        name,
        "normal",
        &[("GIT_DIR", "../.git")],
    );
    child(
        &project,
        &project,
        name,
        "partial",
        &[("GIT_DIR", "../.git"), ("GIT_WORK_TREE", "..")],
    );

    // A linked worktree shares objects but has its own index. The hook's
    // alternate must not leak to another worktree or an unrelated project.
    fs::write(repo.0.join("second").join(name), &original).unwrap();
    child(&linked, &linked, name, "normal", &[]);
    child(&project, &linked, name, "common", &[]);
    let other = Repo::new("hook-other");
    child(&project, &other.project(), name, "common", &[]);
    assert_eq!(fs::read(index).unwrap(), alternate);
    assert_eq!(fs::read(repo.0.join(".git/index")).unwrap(), original);
}

#[test]
fn both_snapshots_keep_their_own_tracked_but_ignored_files() {
    let repo = Repo::new("ignored");
    repo.file("module/ignored/previous", "tracked");
    repo.git(&["add", "module/ignored/previous"]);
    repo.file("module/.gitignore", "ignored/\n");
    repo.commit();
    repo.git(&["rm", "--quiet", "module/ignored/previous"]);
    repo.file("module/ignored/current", "staged");
    repo.git(&["add", "--force", "module/ignored/current"]);
    repo.file("module/ignored/local", "unstaged");
    for staged in [false, true] {
        let snapshot = TemporalSnapshot::prepare(&repo.project(), "HEAD", staged).unwrap();
        for (root, file) in [
            (snapshot.previous(), "previous"),
            (snapshot.candidate(), "current"),
        ] {
            let inputs = siv_store::walk_target_files(root, root).unwrap();
            assert!(
                inputs.contains(&root.join("ignored").join(file)),
                "{inputs:?}"
            );
            assert!(!inputs.contains(&root.join("ignored/local")));
            assert!(!inputs.iter().any(|p| p.starts_with(root.join(".git"))));
        }
    }
}

#[cfg(unix)]
#[test]
fn git_paths_keep_repository_bytes_outside_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let mut repo = Repo::new("bytes-root");
    let name = [
        format!("siv-path-{}-", std::process::id()).as_bytes(),
        b"\xff",
    ]
    .concat();
    let path = repo.0.with_file_name(std::ffi::OsStr::from_bytes(&name));
    fs::rename(&repo.0, &path).unwrap();
    repo.0 = path;
    repo.file("module/a file", "new");
    repo.git(&["add", "module/a file"]);
    for staged in [false, true] {
        let snap = TemporalSnapshot::prepare(&repo.project(), "HEAD", staged).unwrap();
        assert_eq!(fs::read(snap.previous().join("a file")).unwrap(), b"common");
        assert_eq!(fs::read(snap.candidate().join("a file")).unwrap(), b"new");
    }
}

#[cfg(unix)]
#[test]
fn symlinks_survive_even_when_global_git_settings_disable_them() {
    if let Some(project) = std::env::var_os("SIV_SNAPSHOT_LINK_TEST") {
        let s = TemporalSnapshot::prepare(&PathBuf::from(project), "HEAD", true).unwrap();
        for root in [s.previous(), s.candidate()] {
            assert_eq!(
                fs::read_link(root.join("link")).unwrap(),
                PathBuf::from("a file")
            );
            assert_eq!(fs::read(root.join("link")).unwrap(), b"common");
        }
        return;
    }
    let repo = Repo::new("link-settings");
    std::os::unix::fs::symlink("a file", repo.project().join("link")).unwrap();
    repo.commit();
    repo.file("home/.gitconfig", "[core]\nsymlinks = false\n");
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("symlinks_survive_even_when_global_git_settings_disable_them")
        .env("SIV_SNAPSHOT_LINK_TEST", repo.project())
        .env("HOME", repo.0.join("home"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn local_inputs_use_checkout_eol_and_ident_while_staged_inputs_stay_raw() {
    let repo = Repo::new("local-eol");
    repo.file("module/.gitattributes", "*.txt text eol=crlf ident\n");
    repo.file("module/deep/file.txt", "a\n$Id$\n");
    repo.file("module/auto", "b\n");
    repo.commit();
    repo.git(&["config", "core.autocrlf", "true"]);
    for name in ["deep/file.txt", "auto"] {
        fs::remove_file(repo.project().join(name)).unwrap();
    }
    let checkout = Command::new("git")
        .current_dir(&repo.0)
        .args(["checkout-index", "--all"])
        .output()
        .unwrap();
    assert!(checkout.status.success());
    let filename = "deep/file.txt";
    let clean = fs::read(repo.project().join(filename)).unwrap();
    assert!(clean.starts_with(b"a\r\n$Id: "));
    let local = TemporalSnapshot::prepare(&repo.project(), "HEAD", false).unwrap();
    assert_eq!(fs::read(local.previous().join(filename)).unwrap(), clean);
    for side in [local.candidate(), local.previous()] {
        assert_eq!(fs::read(side.join("auto")).unwrap(), b"b\r\n");
    }
    let staged = TemporalSnapshot::prepare(&repo.project(), "HEAD", true).unwrap();
    for side in [staged.candidate(), staged.previous()] {
        assert_eq!(fs::read(side.join(filename)).unwrap(), b"a\n$Id$\n");
        assert_eq!(fs::read(side.join("auto")).unwrap(), b"b\n");
    }
    repo.file("module/deep/file.txt", "changed locally\n");
    assert_eq!(
        fs::read(local.candidate().join(filename)).unwrap(),
        b"changed locally\n"
    );
}

#[cfg(unix)]
#[test]
fn nested_filters_are_never_launched_and_only_selected_inputs_block() {
    if let Some(project) = std::env::var_os("SIV_SNAPSHOT_ATTRIBUTE_TEST") {
        let project = PathBuf::from(project);
        let local = TemporalSnapshot::prepare(&project, "HEAD", false).unwrap();
        let file = "deep/data.bin";
        let base = local.previous().join(file);
        let current = local.candidate().join(file);
        local
            .validate_inputs(
                &[project.join("a file")],
                &[local.previous().join("a file")],
            )
            .unwrap();
        let err = local
            .validate_inputs(&[], std::slice::from_ref(&base))
            .unwrap_err();
        assert!(err.to_string().contains("filter"), "{err}");
        // Only the old tree names the external filter.
        local
            .validate_inputs(std::slice::from_ref(&current), &[])
            .unwrap();
        let encoded = project.join("deep/encoded.txt");
        let err = local.validate_inputs(&[encoded], &[]).unwrap_err();
        assert!(err.to_string().contains("working-tree-encoding"), "{err}");
        assert_eq!(fs::read(&base).unwrap(), b"blob");
        let staged = TemporalSnapshot::prepare(&project, "HEAD", true).unwrap();
        staged
            .validate_inputs(
                &[staged.candidate().join(file)],
                &[staged.previous().join(file)],
            )
            .unwrap();
        return;
    }
    let repo = Repo::new("filters");
    repo.file("module/deep/data.bin", "blob");
    repo.file("module/deep/.gitattributes", "*.bin filter=test\n");
    repo.commit();
    repo.file("module/deep/encoded.txt", "new");
    repo.file(
        "module/deep/.gitattributes",
        "*.txt working-tree-encoding=UTF-16LE\n",
    );
    let marker = repo.0.join("ran");
    repo.file(
        "home/.gitconfig",
        &format!(
            "[filter \"test\"]\nsmudge = touch '{}' && cat\n",
            marker.display()
        ),
    );
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("nested_filters_are_never_launched_and_only_selected_inputs_block")
        .env("SIV_SNAPSHOT_ATTRIBUTE_TEST", repo.project())
        .env("HOME", repo.0.join("home"))
        .output()
        .unwrap();
    assert!(!marker.exists(), "a configured filter ran during checkout");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

use serde_json::{Value, json};
use siv_ir::{
    fact::FactRecord,
    manifest::{CacheScope, ExtractorManifest, ExtractorRuntimeConfig, ExtractorTarget},
};
use siv_store::ExtractorSchema;

fn extractor() -> ExtractorManifest {
    serde_json::from_value(json!({
        "package":{"name":"changes","version":"1.0.0"},
        "extractor":{"temporal":true,"dependencies": [], "command":["python3", "emit.py"], "file_patterns":["*.fn"], "cache_scope":"per_target"}
    })).unwrap()
}

fn schema() -> ExtractorSchema {
    let file = siv_lang::parse_file(
        "schema.siv",
        "metamodel raw {
        entity Function { complexity: Int }
        entity Module { complexity: Int }
        relation Function.calls(Function)
    }",
    )
    .unwrap();
    ExtractorSchema::new(std::sync::Arc::new(
        siv_lang::typecheck_files(&[file]).unwrap(),
    ))
}

fn runtime() -> ExtractorRuntimeConfig {
    ExtractorRuntimeConfig {
        targets: vec!["src".into()],
        ..Default::default()
    }
}

// The extractor, rather than the host, knows how to recognize a renamed function.
// Each source line specifies its id, complexity, and an optional previous id.
const EXTRACT: &str = r#"
import json,sys,pathlib
payload = json.load(sys.stdin)
assert payload['cache_scope'] == 'per_target'
current, = payload['targets']
previous = current['previous']
prior = {}
for tag, side, root in [('previous', previous, payload['previous_project_root']), ('current', current, payload['project_root'])]:
    assert pathlib.Path(side['path']).parent == pathlib.Path(root)
    for file in side['files']:
        p = pathlib.Path(file)
        assert p.parent == pathlib.Path(side['path'])
        assert p.suffix == '.fn'
        for line, row in enumerate(p.read_text().splitlines(), 1):
            symbol, complexity, *pair = row.split()
            data = {'snapshot':tag,'fact':{'kind':'entity','id':symbol,'type':'raw.Function',
                    'attrs':{'complexity':int(complexity)},'source_file':file,'line':line}}
            if tag == 'previous':
                prior[symbol] = complexity
            elif pair:
                data['pair'] = {'previous_id':pair[0], 'modified':prior[pair[0]] != complexity}
            print(json.dumps(data))
"#;

#[test]
fn a_real_process_can_compare_a_rename_and_both_sides_affect_the_key() {
    let r = Repo::new("process");
    r.file("module/extractor/emit.py", EXTRACT);
    r.file("module/src/a.fn", "formerly 12\nreused 3\n");
    r.commit();
    let original = r.git(&["rev-parse", "HEAD"]);
    r.file("module/src/a.fn", "formerly 14\nreused 3\n");
    r.commit();
    r.git(&["mv", "module/src/a.fn", "module/src/b.fn"]);
    r.file("module/src/b.fn", "renamed 12 formerly\nreused 3\n");
    r.file("module/src/unrelated.txt", "not an input");
    r.git(&["add", "."]);
    r.file("module/src/b.fn", "renamed 18 formerly\n");
    let run = |against, staged| {
        let s = TemporalSnapshot::prepare(&r.project(), against, staged).unwrap();
        let mut scopes = s
            .extract(
                &s.candidate().join("extractor"),
                &extractor(),
                &runtime(),
                &schema(),
            )
            .unwrap();
        assert_eq!(scopes.len(), 1);
        scopes.pop().unwrap()
    };
    let staged = run(&original, true);
    assert_eq!(staged.current.len(), 2);
    assert_eq!(staged.previous.len(), 2);
    assert!(
        matches!(&staged.current[0], FactRecord::Entity{id,source_file,..} if id=="renamed" && source_file == "src/b.fn")
    );
    assert!(
        matches!(&staged.previous[0], FactRecord::Entity{id,source_file,..} if id=="formerly" && source_file == "src/a.fn")
    );
    assert_eq!(staged.pairs.len(), 1);
    assert_eq!(staged.pairs["renamed"].previous_id, "formerly");
    assert!(!staged.pairs["renamed"].modified);
    assert_eq!(staged.fingerprint, run(&original, true).fingerprint);
    let changed_previous = run("HEAD", true);
    assert_ne!(staged.fingerprint, changed_previous.fingerprint);
    assert!(changed_previous.pairs["renamed"].modified);
    let changed_current = run(&original, false);
    assert_ne!(staged.fingerprint, changed_current.fingerprint);
    assert!(changed_current.pairs["renamed"].modified);
    assert_eq!(changed_current.current.len(), 1);
    r.file("module/src/unrelated.txt", "still irrelevant");
    assert_eq!(
        changed_current.fingerprint,
        run(&original, false).fingerprint
    );
    assert!(!r.project().join(".siv").exists());
}

#[test]
fn temporal_targets_check_the_union_and_never_join_independent_scopes() {
    let r = Repo::new("union");
    r.file("module/extractor/emit.py", EXTRACT);
    r.file("module/old/a.fn", "deleted 1");
    r.file("module/empty/.keep", "");
    r.commit();
    r.git(&["rm", "-qr", "module/old"]);
    r.file("module/added/b.fn", "created 2");
    let s = TemporalSnapshot::prepare(&r.project(), "HEAD", false).unwrap();
    let run = |m: &ExtractorManifest, cfg: &ExtractorRuntimeConfig| {
        s.extract(&s.candidate().join("extractor"), m, cfg, &schema())
    };
    let mut cfg = runtime();
    cfg.targets = vec![
        "old".into(),
        "empty/../added".into(),
        ExtractorTarget::optional("empty"),
    ];
    let mut m = extractor();
    let scopes = run(&m, &cfg).unwrap();
    assert_eq!(scopes.len(), 2);
    assert_eq!(scopes[0].scope_key, "added");
    assert_eq!((scopes[0].previous.len(), scopes[0].current.len()), (0, 1));
    assert_eq!((scopes[1].previous.len(), scopes[1].current.len()), (1, 0));
    for missing in [ExtractorTarget::optional("missing"), "missing".into()] {
        cfg.targets = vec![missing];
        assert!(matches!(
            run(&m, &cfg),
            Err(siv_store::StoreError::TargetInaccessible { .. })
        ));
    }
    cfg.targets = vec!["empty".into()];
    assert!(matches!(
        run(&m, &cfg),
        Err(siv_store::StoreError::EmptyTarget { .. })
    ));
    cfg.targets = vec![ExtractorTarget::optional("../absent")];
    assert!(run(&m, &cfg).is_err());
    m.extractor.cache_scope = CacheScope::PerFile;
    assert!(
        run(&m, &runtime())
            .unwrap_err()
            .to_string()
            .contains("per_target")
    );
}

#[test]
fn malformed_snapshots_and_ambiguous_pairs_cannot_appear_as_ordinary_facts() {
    let r = Repo::new("strict");
    r.file("module/src/a.fn", "present 1");
    r.file("module/extractor/emit.py", "import sys,json\nfor row in json.load(sys.stdin)['options']['rows']: print(json.dumps(row))\n");
    r.commit();
    let s = TemporalSnapshot::prepare(&r.project(), "HEAD", false).unwrap();
    let run = |rows: Vec<Value>| {
        let mut cfg = runtime();
        cfg.options.insert("rows".into(), json!(rows));
        s.extract(
            &s.candidate().join("extractor"),
            &extractor(),
            &cfg,
            &schema(),
        )
    };
    let entity = |side, id| json!({"snapshot":side, "fact":{"kind":"entity","type":"raw.Function","id":id,"attrs":{"complexity":12}}});
    let old = entity("previous", "a");
    let mut current = entity("current", "a");
    current["pair"] = json!({"previous_id":"a","modified":false});
    let pair = current["pair"].clone();
    let mut link = json!({"snapshot":"current","fact":{"kind":"relation","from":"a","to":"a","name":"raw.Function.calls"}});
    let valid = run(vec![old.clone(), current.clone(), link.clone()]).unwrap();
    assert_eq!(valid[0].previous.len(), 1);
    assert_eq!(valid[0].current.len(), 2);
    assert!(serde_json::from_value::<FactRecord>(old.clone()).is_err());
    link["pair"] = pair.clone();
    let mut second = current.clone();
    second["fact"]["id"] = json!("b");
    for rows in [
        vec![old["fact"].clone()],
        vec![current.clone()],
        vec![old.clone(), old.clone()],
        vec![old.clone(), current.clone(), second],
        vec![old.clone(), current.clone(), link],
    ] {
        assert!(run(rows.clone()).is_err(), "{rows:?}");
    }
    for (side, key, value) in [
        ("current", "/snapshot", json!("other")),
        ("current", "/pair", Value::Null),
        ("current", "/pair", json!({"previous_id":"a"})),
        (
            "current",
            "/pair",
            json!({"previous_id":"a","modified":false,"typo":0}),
        ),
        ("current", "/fact/type", json!("raw.Module")),
        ("current", "/fact/source_file", json!("../other")),
        ("current", "/fact/snapshot", json!("previous")),
        ("current", "/fact/previous_id", json!("a")),
        ("current", "/fact/modified", json!(true)),
        ("current", "/fact/pair", pair.clone()),
        ("previous", "/pair", pair),
        ("previous", "/fact/attrs", json!({})),
        ("previous", "/fact/type", json!("raw.Unknown")),
        ("current", "/fact/id", json!("__system__")),
    ] {
        let mut rows = vec![old.clone(), current.clone()];
        let mut field = &mut rows[usize::from(side == "current")];
        for part in key.trim_start_matches('/').split('/') {
            field = &mut field[part];
        }
        *field = value;
        assert!(run(rows.clone()).is_err(), "{rows:?}");
    }
}

#[test]
fn only_selected_local_temporal_files_need_supported_checkout_transforms() {
    let r = Repo::new("conversions");
    r.file("module/src/.gitattributes", "*.bin filter=custom\n");
    r.file("module/src/file.bin", "opaque");
    r.file("module/src/app.fn", "original 7 original\n");
    r.file("module/extractor/emit.py", EXTRACT);
    r.commit();
    let run = |staged| {
        let s = TemporalSnapshot::prepare(&r.project(), "HEAD", staged).unwrap();
        s.extract(
            &s.candidate().join("extractor"),
            &extractor(),
            &runtime(),
            &schema(),
        )
    };
    assert_eq!(run(false).unwrap()[0].pairs.len(), 1);
    r.file("module/src/.gitattributes", "*.fn filter=custom\n");
    let err = run(false).unwrap_err().to_string();
    assert!(err.contains("app.fn") && err.contains("filter"), "{err}");
    r.git(&["add", "module/src/.gitattributes"]);
    assert_eq!(run(true).unwrap()[0].pairs.len(), 1);
    r.commit();
    r.file("module/src/.gitattributes", "");
    assert!(run(false).unwrap_err().to_string().contains("filter"));
}

#[test]
fn shared_temporal_nodes_require_identical_facts_and_correspondence_across_targets() {
    let r = Repo::new("shared");
    let one = r#"
import json,sys
target,=json.load(sys.stdin)["targets"]
right=target["scope_key"]=="b"
for tag in ["previous","current"]:
    row={"snapshot":tag,"fact":{"kind":"entity","id":"shared","type":"raw.Module","attrs":{"complexity":1}}}
    if tag=="current":
        row["pair"]={"previous_id":"shared","modified":False}
    # variant
    print(json.dumps(row))
"#;
    r.file("module/extractor/emit.py", one);
    r.file("module/a/a.fn", "x");
    r.file("module/b/b.fn", "y");
    r.commit();
    let snapshot = TemporalSnapshot::prepare(&r.project(), "HEAD", false).unwrap();
    let mut cfg = runtime();
    cfg.targets = vec!["a".into(), "b".into()];
    let run = || {
        snapshot.extract(
            &snapshot.candidate().join("extractor"),
            &extractor(),
            &cfg,
            &schema(),
        )
    };
    let scopes = run().unwrap();
    assert_eq!(scopes.len(), 2);
    assert_eq!(scopes[0].pairs, scopes[1].pairs);
    for variant in [
        r#"if right: row["fact"]["attrs"]["complexity"]=2"#,
        r#"if right and tag=="current": row["pair"]["modified"]=True"#,
        r#"if right and tag=="current": del row["pair"]"#,
        r#"if right and tag=="current": row["fact"]["id"]="new""#,
    ] {
        r.file(
            "module/extractor/emit.py",
            &one.replace("# variant", variant),
        );
        let err = run().unwrap_err();
        assert!(err.to_string().contains("across targets"), "{err}");
    }
}

#[test]
fn paired_cache_retires_targets_and_rejects_invalid_history_pairs_and_current_rows() {
    let r = Repo::new("cache");
    r.file("module/extractor/emit.py", EXTRACT);
    r.file("module/a/a.fn", "a 10 a");
    r.file("module/b/b.fn", "b 11 b");
    r.commit();
    let snap = TemporalSnapshot::prepare(&r.project(), "HEAD", false).unwrap();
    let db = r.0.join("cache.db");
    let run = |store: &mut siv_store::FactStore, targets: &[&str]| {
        let mut cfg = runtime();
        cfg.targets = targets.iter().map(|t| (*t).into()).collect();
        let m = extractor();
        snap.prepare_extractor(&snap.candidate().join("extractor"), &m, &cfg, &schema())?
            .execute_project(store, false)
    };
    let count = |s: &siv_store::FactStore| {
        s.connection()
            .query_row("SELECT count(*) FROM main.temporal_batches", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    let mut store = siv_store::FactStore::open(&db).unwrap();
    let both = &["a", "b"];
    let (_, first) = run(&mut store, both).unwrap();
    assert_eq!(first.scopes_extracted, 2);
    drop(store);
    let mut store = siv_store::FactStore::open(&db).unwrap();
    assert_eq!(run(&mut store, both).unwrap().1.cache_hits, 2);
    r.file("module/b/b.fn", "b 14 b");
    let (facts, changed) = run(&mut store, both).unwrap();
    assert!(facts[1].pairs["b"].modified);
    assert_eq!((changed.cache_hits, changed.scopes_extracted), (1, 1));
    assert_eq!(count(&store), 2);
    assert_eq!(run(&mut store, &["a"]).unwrap().1.scopes_removed, 1);
    assert_eq!(count(&store), 1);
    for sql in [
        "UPDATE main.temporal_batches SET history=CAST(replace(CAST(history AS TEXT),'false','true') AS BLOB)",
        "UPDATE main.temporal_batches SET history=x'01'",
        "UPDATE main.raw_entities SET attrs_json='{}'",
        "DELETE FROM main.temporal_batches",
    ] {
        assert_eq!(store.connection().execute(sql, []).unwrap(), 1);
        let err = run(&mut store, &["a"]).unwrap_err();
        assert!(err.to_string().contains("--invalidate-cache"), "{err}");
        store.clear_non_manual_extractor("changes").unwrap();
        assert_eq!(count(&store), 0);
        assert_eq!(run(&mut store, &["a"]).unwrap().1.scopes_extracted, 1);
    }
    store.prune_unconfigured_extractors(&[]).unwrap();
    assert_eq!(count(&store), 0);
    run(&mut store, both).unwrap();
    store.clear_all().unwrap();
    assert_eq!(count(&store), 0);
}
