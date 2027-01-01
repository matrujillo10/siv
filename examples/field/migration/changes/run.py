"""Compare the gallery's API files and guides in a disposable Git repository."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
GUIDE, IGNORES = "changes.guide", "changes.ignores"


def exercise(root):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL="")

    def git(*args):
        return subprocess.check_output(
            ["git", "-c", f"core.hooksPath={os.devnull}", "-c", "user.name=Gallery",
             "-c", "user.email=gallery@example.org", *args], cwd=root, env=env, text=True,
        ).strip()

    def accept(label):
        git("add", "features", "extractor", "policy", "siv")
        git("commit", "-qm", label)
        git("update-ref", "refs/remotes/origin/main", "HEAD")
        return git("rev-parse", "HEAD")

    def siv(*args, code=0):
        result = subprocess.run(["siv", "--format", "json", *args], cwd=root, env=env,
                                text=True, stdout=subprocess.PIPE)
        if result.returncode != code:
            raise AssertionError(f"{args} exited {result.returncode}, expected {code}\n{result.stdout}")
        return json.loads(result.stdout)

    def check(label, changed, failure=None, *flags):
        tree = git("write-tree") if "--staged" in flags else None
        report = siv("run", *flags, code=int(failure is not None))
        snapshots = report["snapshots"]
        coverage = {v["rule"]: v["entities_evaluated"] for v in report["verdicts"]}
        if (snapshots["base_commit"] != base or snapshots.get("staged_tree") != tree
                or (tree and git("write-tree") != tree)
                or snapshots["previous_targets"]["feature-files"][0]["matched_files"] != 4
                or report["extractors"][0]["targets"][0]["matched_files"] != 4
                or report["l1"]["status"] != "pass" or coverage != {GUIDE: changed, IGNORES: 2}):
            raise AssertionError(f"{label}: {report}")
        for verdict in report["verdicts"]:
            failed = verdict["rule"] == failure
            hits = [(f["tuple"], f["source_file"], f["line"]) for f in verdict["findings"]]
            if (verdict["status"] != ("FAIL" if failed else "PASS")
                    or hits != ([(["prints/api.py"], "features/prints/api.py", 1)] if failed else [])):
                raise AssertionError(f"{label}: {verdict}")
        result = f"FAIL {failure} at features/prints/api.py:1" if failure else "PASS"
        print(f"{label:<32} {result}")

    for name in ("siv", "policy", "extractor"):
        shutil.copytree(HERE / name, root / name, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    fixture = root / "extractor/l2/fixtures/revision/input"
    features = root / "features"
    shutil.copytree(fixture / "previous", features)
    if siv("check", "--strict")["rules_checked"] != 2:
        raise AssertionError("Expected two active rules")
    for package in ("extractor", "policy"):
        if not siv("certify", package)["certified"]:
            raise AssertionError(f"Certification failed for {package}")
    cases = siv("test", "--integration")["cases"]
    if {case["case"] for case in cases} != {"added.toml", "misplaced.toml", "transfer.toml"}:
        raise AssertionError(cases)

    print("Certified both packages. All three integration cases matched.")
    git("init", "-q", "--template=")
    base = accept("Start with one inline type ignore in prints")
    check("Unchanged", 0)
    shutil.copytree(fixture / "current", features, dirs_exist_ok=True)
    check("Wrong guide and spacing only", 1, GUIDE)
    git("add", "features")
    guide = features / "prints/guide.md"
    guide.write_text("Use `caption(photo, uppercase=True)` for capitals.\n")
    check("Correct guide, still one ignore", 1)
    check("Fix left unstaged", 1, GUIDE, "--staged")

    api = features / "prints/api.py"
    original = api.read_text()
    api.write_text(original.replace("else title", 'else photo["title"]  # type: ignore[return-value]'))
    check("One ignore grows to two", 1, IGNORES)
    check("Replay without cache", 1, IGNORES, "--no-cache")
    assignment = 'title: str = photo["title"]  # type: ignore[assignment]'
    api.write_text(original.replace(assignment, 'title = photo["title"] or ""'))
    check("Remove the ignore", 1)
    base = accept("Merge the documented change with no ignores")
    api.write_text(original)
    check("Reintroduce one after merge", 0, IGNORES)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as scratch:
        exercise(Path(scratch))
