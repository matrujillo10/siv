"""Check a synthetic fixture or a pinned Starlette tree without importing either."""
import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REVISION = "a82d6354056b4a4e6454d95868677077b7fbb60d"


def load_starlette(repo, target):
    def git(*args):
        return subprocess.check_output(["git", "-C", repo, *args])

    folder = "starlette/middleware"
    paths = git("ls-tree", "-r", "--name-only", REVISION, "--", folder)
    for source in paths.decode().splitlines():
        if source.endswith(".py"):
            path = target / Path(source).relative_to(folder)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(git("show", f"{REVISION}:{source}"))


def check(project, label, files, subjects, extracted, findings, *extra):
    cmd = ["siv", "--project", project, "run", "--format", "json", "--profile", *extra]
    result = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
    expected = 1 if findings else 0
    if result.returncode != expected:
        raise AssertionError(f"{label}: exit {result.returncode}\n{result.stdout}")
    report = json.loads(result.stdout)
    rule, = report["verdicts"]
    runtime, = report["profile"]["extractors"]
    actual = sorted((f["entity_id"], f["line"]) for f in rule["findings"])
    if (
        rule["rule"] != "web.entry"
        or rule["status"] != ("FAIL" if findings else "PASS")
        or rule["entities_evaluated"] != subjects
        or runtime["files"] != files
        or runtime["scopes_extracted"] != extracted
        or actual != sorted(findings)
    ):
        raise AssertionError(f"{label}: {result.stdout}")
    print(f"{label}: {rule['status']}, {files} files, {subjects} wrappers, "
          f"{extracted} extracted, findings {actual}")


def exercise(project, repo):
    target = project / "middleware"
    if repo is None:
        fixture = project / "extractor/l2/fixtures/small/input"
        shutil.copytree(fixture, target)
        check(project, "fixture", 1, 3, 1, [
            ("middleware/example.py:MissingMiddleware", 15),
            ("middleware/example.py:SyncMiddleware", 11),
        ])
        return

    load_starlette(repo, target)
    check(project, "cold", 13, 12, 13, [])
    check(project, "warm", 13, 12, 0, [])
    path = target / "httpsredirect.py"
    original = path.read_bytes()
    arguments = b"receive: Receive, send: Send"
    if original.count(arguments) != 1:
        raise AssertionError("Expected one signature in the pinned module")
    path.write_bytes(original.replace(arguments, b"send: Send, receive: Receive"))
    violation = [("middleware/httpsredirect.py:HTTPSRedirectMiddleware", 10)]
    check(project, "swapped parameters", 13, 12, 1, violation)
    check(project, "uncached control", 13, 12, 13, violation, "--no-cache")
    path.write_bytes(original)
    check(project, "restored", 13, 12, 1, [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--starlette", type=Path, help="local Git repo containing the pinned commit")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        project = Path(work)
        for name in ["siv", "policy", "extractor"]:
            shutil.copytree(ROOT / name, project / name, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
        siv = ["siv", "--project", project]
        subprocess.run([*siv, "verify", "--strict"], check=True)
        for package in ("extractor", "policy"):
            subprocess.run([*siv, "test-l2", project / package], check=True)
        exercise(project, args.starlette)
