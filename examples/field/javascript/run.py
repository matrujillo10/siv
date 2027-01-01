"""Check literal CommonJS imports on a synthetic package or pinned Express sources."""
import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REVISION = "cd7d4397c398a3f3ecadeaf9ef6ac1377bd414c4"


def load_express(repo, target):
    def git(*args):
        return subprocess.check_output(["git", "-C", repo, *args])

    paths = git("ls-tree", "-r", "--name-only", REVISION, "package.json", "index.js", "lib")
    for name in paths.decode().splitlines():
        if name != "package.json" and not name.endswith(".js"):
            continue
        file = target / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(git("cat-file", "blob", f"{REVISION}:{name}"))


def exercise(project, repo):
    subprocess.run(
        ["npm", "ci", "--ignore-scripts", "--no-fund", "--no-audit"],
        cwd=project / "extractor", check=True,
    )

    def siv(*args, code=0):
        result = subprocess.run(
            ["siv", "--format", "json", *args], cwd=project, stdout=subprocess.PIPE, text=True,
        )
        if result.returncode != code:
            raise AssertionError(f"{args}: exit {result.returncode}\n{result.stdout}")
        return json.loads(result.stdout)

    if siv("verify", "--strict")["rules_checked"] != 1:
        raise AssertionError("Expected one checked rule")
    for package in ("extractor", "policy"):
        if not siv("test-l2", package)["certified"]:
            raise AssertionError(f"{package} failed certification")

    def check(label, files, loads, facts, extracted, finding=None, *extra):
        report = siv("run", "--profile", *extra, code=1 if finding else 0)
        rule, = report["verdicts"]
        runtime, = report["profile"]["extractors"]
        hits = [(f["source_file"], f["line"], f["entity_id"]) for f in rule["findings"]]
        if (
            rule["rule"] != "packages.declare_runtime_loads"
            or rule["status"] != ("FAIL" if finding else "PASS")
            or rule["entities_evaluated"] != loads
            or runtime["files"] != files
            or runtime["entities"] != facts
            or runtime["scopes_extracted"] != extracted
            or runtime["cache_hits"] != 1 - extracted
            or hits != ([finding] if finding else [])
        ):
            raise AssertionError(f"{label}: {report}")
        print(f"{label}: {rule['status']}, {files} files, {loads} loads, "
              f"{facts} facts, {extracted} extracted, findings {hits}")

    target = project / "source"
    if repo is None:
        shutil.copytree(project / "extractor/l2/fixtures/imports/input", target)
        check("fixture", 3, 3, 4, 1, ("source/lib/math.js", 8, "load:lib/math.js:test-kit:1"))
        return

    load_express(repo, target)
    check("cold", 8, 31, 58, 1)
    check("warm", 8, 31, 58, 0)
    with (target / "lib/view.js").open("ab") as stream:
        stream.write(b"\nrequire('mocha');\n")
    violation = ("source/lib/view.js", 207, "load:lib/view.js:mocha:1")
    check("undeclared", 8, 32, 59, 1, violation)
    check("uncached control", 8, 32, 59, 1, violation, "--no-cache")
    # Touch only the manifest so the last check also tests cache invalidation.
    path = target / "package.json"
    manifest = json.loads(path.read_bytes())
    manifest["dependencies"]["mocha"] = manifest["devDependencies"].pop("mocha")
    path.write_text(json.dumps(manifest), encoding="utf8")
    check("declared", 8, 32, 60, 1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--express", type=Path, help="local Git repo containing the pinned commit")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        project = Path(work)
        for name in ("extractor", "policy", "siv"):
            shutil.copytree(ROOT / name, project / name, ignore=shutil.ignore_patterns(".siv", "node_modules"))
        exercise(project, args.express)
