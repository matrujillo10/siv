"""Check a Go interface against a staged signature change in a disposable project."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
PIN = "484018016424d215c0b87c42f4c9b57d980fbd00"
CLIENT = """package httprouter

import "net/http"

type consumer interface {
    HandlerFunc(string, string, http.HandlerFunc)
}

var _ consumer = (*Router)(nil)
"""


def exercise(root, repo):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GOPROXY="off", GOWORK="off", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CONFIG_NOSYSTEM="1", GIT_NO_REPLACE_OBJECTS="1")
    for name in ("extractor", "policy", "siv"):
        shutil.copytree(HERE / name, root / name, ignore=shutil.ignore_patterns(".siv"))
    binary = root / "bin/siv-httprouter-signatures"
    subprocess.run(["go", "build", "-o", binary, "extractor/main.go"], cwd=root, env=env, check=True)
    env["PATH"] = str(binary.parent) + os.pathsep + env["PATH"]

    def git(*args, cwd=root):
        return subprocess.check_output(
            ["git", "-c", f"core.hooksPath={os.devnull}", "-c", "user.name=Example",
             "-c", "user.email=test@example.org", *args], env=env, cwd=cwd,
        )

    def siv(*args, code=0):
        result = subprocess.run(["siv", "--format", "json", *args], cwd=root, env=env,
                                text=True, stdout=subprocess.PIPE)
        if result.returncode != code:
            raise AssertionError(f"{args}: exit {result.returncode}\n{result.stdout}")
        return json.loads(result.stdout)

    src = root / "src"
    src.mkdir()
    (src / "go.mod").write_text("module example.org/router\n\ngo 1.20\n")
    (src / "client.go").write_text(CLIENT)
    path = src / "router.go"
    if repo:
        for name in ("router.go", "tree.go", "path.go"):
            (src / name).write_bytes(git("cat-file", "blob", f"{PIN}:{name}", cwd=repo))
        original = path.read_text()
        changed = original.replace(
            "handler http.HandlerFunc) {",
            "callback func(http.ResponseWriter, *http.Request)) {\n\thandler := http.HandlerFunc(callback)",
        )
        methods, legacy, line = 13, 3, 356
    else:
        fixture = root / "extractor/l2/fixtures/change/input"
        original = (fixture / "previous/router.go").read_text()
        changed = (fixture / "current/router.go").read_text()
        path.write_text(original)
        methods, legacy, line = 1, 1, 7

    def compile_client(ok):
        result = subprocess.run(["go", "build", "."], cwd=src, env=env, text=True,
                                stderr=subprocess.PIPE)
        if (result.returncode == 0) != ok or (not ok and "wrong type for method HandlerFunc" not in result.stderr):
            raise AssertionError(result.stderr)

    def anchor():
        git("add", "src", "siv", "policy", "extractor")
        git("commit", "-qm", "Reference API")
        git("update-ref", "refs/remotes/origin/main", "HEAD")
        return git("rev-parse", "HEAD").decode().strip()

    git("init", "-q")
    anchor()
    compile_client(True)
    siv("check", "--strict")
    for package in ("extractor", "policy"):
        if not siv("certify", package)["certified"]:
            raise AssertionError(package)
    siv("baseline", "freeze", "--rule", "api.limit")
    base = anchor()

    def check(label, broken, *flags):
        report = siv("run", *flags, code=int(broken))
        by_rule = {v["rule"]: v for v in report["verdicts"]}
        signatures = by_rule["api.compatible"]
        accepted = by_rule["api.limit"]["baselined_findings"]
        findings = [(f["entity_id"], f["source_file"], f["line"]) for f in signatures["findings"]]
        if (report["snapshots"]["base_commit"] != base
                or signatures["entities_evaluated"] != methods
                or signatures["status"] != ("FAIL" if broken else "PASS")
                or findings != ([("Router.HandlerFunc", "src/router.go", line)] if broken else [])
                or by_rule["api.preserve"]["status"] != "PASS"
                or by_rule["api.limit"]["status"] != "BASELINED"
                or len(accepted) != legacy):
            raise AssertionError(f"{label}: {report}")
        debt, = [f for f in accepted if f["entity_id"] == "Router.HandlerFunc"]
        if debt["evidence"]["baseline"] != {"field": "m.arity", "current": 3, "frozen": 3}:
            raise AssertionError(debt)
        print(f"{label}: methods={methods}, baselined={legacy}, signature={signatures['status']}")
        return signatures["findings"], accepted

    before = check("Original", False)
    path.write_text(changed)
    compile_client(False)
    git("add", "src/router.go")
    after = check("Changed", True)
    path.write_text(original)
    if before != check("Local repair", False):
        raise AssertionError("Repair did not restore the original evidence")
    # Keep the accepted counts in the index while deleting the local copy.
    (root / "siv/baselines/api.limit.json").unlink()
    if after != check("Staged change", True, "--staged"):
        raise AssertionError("The index did not preserve the original finding and baseline")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--httprouter", type=Path, help="local Git repository containing the pinned commit")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        exercise(Path(work), args.httprouter)
