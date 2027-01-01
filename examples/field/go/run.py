"""Exercise the Go import boundary on synthetic files or a pinned chi revision."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REVISION = "71307f9b7e4e9527638bc951c42b782cd1560331"


def load_chi(repo, target):
    def git(*args):
        return subprocess.check_output(["git", "-C", repo, *args])

    for name in git("ls-tree", "-r", "--name-only", REVISION).decode().splitlines():
        if not name.endswith(".go") or name.endswith("_test.go"):
            continue
        if Path(name).parent not in (Path("."), Path("middleware")):
            continue
        file = target / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(git("cat-file", "blob", f"{REVISION}:{name}"))


def exercise(project, repo):
    env = os.environ.copy()
    binary = project / "bin/siv-go-imports"
    subprocess.run(["go", "build", "-o", binary, "extractor/main.go"], cwd=project, check=True)
    env["PATH"] = str(binary.parent) + os.pathsep + env["PATH"]

    def siv(*args, code=0):
        cmd = ["siv", *args, "--format", "json"]
        result = subprocess.run(cmd, cwd=project, env=env, stdout=subprocess.PIPE, text=True)
        if result.returncode != code:
            raise AssertionError(f"{args}: exit {result.returncode}\n{result.stdout}")
        return json.loads(result.stdout)

    if siv("verify", "--strict")["rules_checked"] != 1:
        raise AssertionError("Expected one checked rule")
    for package in ("extractor", "policy"):
        if not siv("test-l2", package)["certified"]:
            raise AssertionError(f"{package} failed certification")

    def check(label, files, imports, subjects, extracted, finding=None, *extra):
        report = siv("run", "--profile", *extra, code=1 if finding else 0)
        rule, = report["verdicts"]
        runtime, = report["profile"]["extractors"]
        hits = [(f["entity_id"], f["line"]) for f in rule["findings"]]
        if (
            rule["rule"] != "router.profiling_boundary"
            or rule["status"] != ("FAIL" if finding else "PASS")
            or runtime["files"] != files
            or runtime["entities"] != imports
            or runtime["scopes_extracted"] != extracted
            or rule["entities_evaluated"] != subjects
            or hits != ([finding] if finding else [])
        ):
            raise AssertionError(f"{label}: {report}")
        print(f"{label}: {rule['status']}, {files} files, {imports} imports, "
              f"{subjects} evaluated, {extracted} extracted, findings {hits}")

    target = project / "source"
    if repo is None:
        shutil.copytree(project / "extractor/l2/fixtures/small/input", target)
        check("fixture", 1, 2, 2, 1, ("source/routes.go#net/http/pprof#1", 5))
        return
    load_chi(repo, target)
    check("cold", 36, 113, 18, 36)
    check("warm", 36, 113, 18, 0)
    chain = target / "chain.go"
    original = chain.read_bytes()
    package, rest = original.split(b"\n", 1)
    chain.write_bytes(package + b'\n\nimport _ "net/http/pprof"\n' + rest)
    violation = ("source/chain.go#net/http/pprof#1", 3)
    check("blank import", 36, 114, 19, 1, violation)
    check("uncached control", 36, 114, 19, 36, violation, "--no-cache")
    chain.write_bytes(original)
    check("restored", 36, 113, 18, 1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chi", type=Path, help="local go-chi/chi clone containing v5.2.1")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        project = Path(work)
        for folder in ("siv", "policy", "extractor"):
            shutil.copytree(ROOT / folder, project / folder, ignore=shutil.ignore_patterns(".siv"))
        exercise(project, args.chi)
