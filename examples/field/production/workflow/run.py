"""Put both gallery policies in one standalone project and exercise a real Git hook and clean checkouts."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
GALLERY = HERE.parent
FEATURES = GALLERY / "changes/extractor/l2/fixtures/revision/input"
ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
ENV.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL="")
RULES = {
    "release.pool", "release.timeout", "release.lease", "release.batch_reads",
    "release.test", "release.story", "release.album_reference", "changes.guide", "changes.ignores",
}
REGRESSIONS = {
    "release.timeout": [("app/jobs/export.py", 2)],
    "changes.guide": [("features/prints/api.py", 1)],
}


def run(repo, *args, code=0):
    result = subprocess.run(args, cwd=repo, text=True, env=ENV, capture_output=True)
    if result.returncode != code:
        raise AssertionError(f"{args} exited {result.returncode}, expected {code}\n{result.stdout}\n{result.stderr}")
    return result


def git(repo, *args):
    return run(repo, "git", "-c", f"core.hooksPath={os.devnull}", *args).stdout.strip()


def create(repo):
    repo.mkdir()
    for source, destination in (
        (HERE / "config", "siv"), (HERE / "hooks", "hooks"),
        (GALLERY / "app", "app"), (FEATURES / "previous", "features"),
        (GALLERY / "policy", "packages/release"), (GALLERY / "changes/policy", "packages/changes"),
        (GALLERY / "workers", "packages/workers"), (GALLERY / "ui", "packages/ui"),
        (GALLERY / "changes/extractor", "packages/features"), (GALLERY.parents[2] / "stdlib/sql", "packages/sql"),
    ):
        shutil.copytree(source, repo / destination, ignore=shutil.ignore_patterns(".siv", "__pycache__", "target"))
    bindings = repo / "siv/bindings"
    bindings.mkdir()
    shutil.copyfile(GALLERY / "siv/binder.siv", bindings / "release.siv")
    shutil.copyfile(GALLERY / "changes/siv/binder.siv", bindings / "changes.siv")
    shutil.copyfile(GALLERY / "siv/exceptions.siv", repo / "siv/exceptions.siv")
    (repo / ".gitignore").write_text("/.siv/\n")
    git(repo, "init", "-q", "--template=", "-b", "example")
    git(repo, "config", "user.name", "Gallery")
    git(repo, "config", "user.email", "gallery@example.org")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "Assemble the gallery")
    git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
    # The static walkthrough exercises the missing test before accepting this one known finding.
    run(repo, "siv", "baseline", "freeze", "--rule", "release.test")
    git(repo, "add", "siv")
    git(repo, "commit", "-qm", "Record the missing Tile test")
    git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
    return git(repo, "rev-parse", "HEAD")


def verify(repo, base, label, *flags, broken=False):
    expected = {rule: "PASS" for rule in RULES}
    expected["release.test"] = "BASELINED"
    required = REGRESSIONS if broken else {}
    expected.update(dict.fromkeys(required, "FAIL"))
    tree = git(repo, "write-tree") if "--staged" in flags else None
    result = run(repo, "siv", "run", "--format", "json", "--jobs", "2", *flags, code=int(broken))
    report = json.loads(result.stdout)
    verdicts = report["verdicts"]
    usage, = report["exception_usage"]
    findings = {v["rule"]: v["findings"] for v in verdicts if v["findings"]}
    locations = {rule: [(f["source_file"], f["line"]) for f in hits] for rule, hits in findings.items()}
    debt = [f["entity_id"] for v in verdicts for f in v.get("baselined_findings", [])]
    if (report["snapshots"]["base_commit"] != base or report["snapshots"].get("staged_tree") != tree
            or report["l1"]["status"] != "pass" or report["errors"] or report["failed"] != len(required)
            or len(verdicts) != len(RULES) or {v["rule"]: v["status"] for v in verdicts} != expected
            or locations != required or debt != ["app/widgets/Tile.tsx"]
            or usage["name"] != "internal_view" or usage["matched_violations"] != 1 or not usage["conclusive"]):
        raise AssertionError(report)
    print(f"{label:<26} exit {result.returncode} · {report['failed']} blocking rules · 1 baselined · 1 exception used")
    for rule, hits in locations.items():
        for path, line in hits:
            print(f"  {rule} at {path}:{line}")
    return findings


def exercise(repo):
    base = create(repo)
    if json.loads(run(repo, "siv", "check", "--strict", "--format", "json").stdout)["rules_checked"] != len(RULES):
        raise AssertionError("Expected nine rules across both models")
    verify(repo, base, "Initial checkout")
    pools = repo / "app/pools.toml"
    original = pools.read_text()
    pools.write_text(original.replace("limit_s = 30", "limit_s = 20"))
    api = "prints/api.py"
    shutil.copyfile(FEATURES / "current" / api, repo / "features" / api)
    git(repo, "add", "app", "features")
    tree = git(repo, "write-tree")
    pools.write_text(original)
    (repo / "features/prints/guide.md").write_text("Use caption(photo, uppercase=True) for capitals.\n")
    verify(repo, base, "Repairs in editor")
    failures = verify(repo, base, "Index without repairs", "--staged", broken=True)
    commit = ("git", "-c", "core.hooksPath=hooks", "commit", "-qm", "Offer uppercase captions")
    rejected = run(repo, *commit, code=1)
    if (git(repo, "rev-parse", "HEAD") != base or git(repo, "write-tree") != tree
            or not all(rule in rejected.stderr for rule in failures)):
        raise AssertionError(rejected)
    print("Hook rejected the commit. The index and HEAD are unchanged.")
    # Simulate CI receiving the bad tree even if a contributor skipped their hook.
    candidate = git(repo, "commit-tree", tree, "-p", base, "-m", "Test rejected tree in isolation")
    ci = repo.parent / "ci"
    git(repo, "worktree", "add", "-q", "--detach", str(ci), candidate)
    other = verify(ci, base, "CI on rejected tree", "--no-cache", "--against", base, broken=True)
    if other != failures:
        raise AssertionError((failures, other))
    git(repo, "add", "app", "features")
    run(repo, *commit)
    print("Hook accepted the repaired commit.")
    clean = repo.parent / "accepted"
    git(repo, "worktree", "add", "-q", "--detach", str(clean), "HEAD")
    verify(clean, base, "CI on repaired commit", "--no-cache", "--against", base)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--create", type=Path, metavar="NEW_DIR", help="leave a fresh example for hands-on use")
    args = parser.parse_args()
    if args.create:
        create(args.create)
        print(f"Created {args.create}. Run siv run inside it. No hooks were enabled.")
    else:
        with tempfile.TemporaryDirectory() as work:
            exercise(Path(work) / "gallery")
