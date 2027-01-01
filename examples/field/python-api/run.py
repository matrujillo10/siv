"""Check public signatures in a temporary Git project, without fetching or importing code."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent
# Commit, source directory, module, declaration, selected files, annotated functions.
STARLETTE = ("a82d6354056b4a4e6454d95868677077b7fbb60d", "starlette",
             "authentication.py", "has_required_scope", 36, 16)
FLASK = ("49943b5a94413a530761350f04e896f76e8d620e", "src/flask",
         "helpers.py", "get_load_dotenv", 24, 42)
FIXTURE = (None, None, "api.py", "format_name", 1, 1)

# Do not inherit a calling hook's index, working tree, signing policy or remote access.
ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
ENV.update(GIT_ALLOW_PROTOCOL="", GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")


def git(repo, *args):
    return subprocess.check_output(
        ["git", "-C", repo, "-c", f"core.hooksPath={os.devnull}",
         "-c", "user.name=SIV example", "-c", "user.email=example@example.org", *args],
        env=ENV,
    )


def setup(project, repo, rev, folder):
    for name in ("siv", "policy", "extractor"):
        shutil.copytree(ROOT / name, project / name, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    subprocess.run(["siv", "test", "--integration"], cwd=project, env=ENV, check=True)
    if repo is None:
        shutil.copytree(ROOT / "extractor/l2/fixtures/signatures/input/previous", project / "src")
    else:
        names = git(repo, "ls-tree", "-r", "--name-only", "-z", rev, "--", folder)
        for name in names.decode().split("\0"):
            if name.endswith(".py"):
                path = project / "src" / Path(name).relative_to(folder)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(git(repo, "cat-file", "blob", f"{rev}:{name}"))
    git(project, "init", "-q")
    git(project, "add", "-f", "src", "siv", "policy", "extractor")
    git(project, "commit", "-qm", "Reference signatures")
    git(project, "update-ref", "refs/remotes/origin/main", "HEAD")
    for args in (["check", "--strict"], ["certify", "extractor"], ["certify", "policy"]):
        subprocess.run(["siv", *args], cwd=project, env=ENV, check=True)
    return git(project, "rev-parse", "HEAD").decode().strip()


def exercise(project, repo, case):
    rev, folder, module, name, files, annotated = case
    base = setup(project, repo, rev, folder)
    path = project / "src" / module
    original = path.read_text()
    line, header = next((i, s) for i, s in enumerate(original.splitlines(), 1)
                        if s.startswith(f"def {name}("))
    if ") -> " not in header:
        raise ValueError(f"expected an annotated declaration of {name}")

    def check(label, changed=0, failure=None, staged=False):
        cmd = ["siv", "--format", "json", "run"] + (["--staged"] if staged else [])
        out = subprocess.run(cmd, cwd=project, env=ENV, text=True, stdout=subprocess.PIPE)
        if out.returncode != int(failure is not None):
            raise AssertionError(f"{label}: exit {out.returncode}\n{out.stdout}")
        report = json.loads(out.stdout)
        snapshots = report["snapshots"]
        removed = int(failure == "api.removal")
        expected = {
            "api.required_inputs": changed,
            "api.removal": removed,
            "api.return_hint": annotated - removed,
        }
        items = report["verdicts"]
        actual = {v["rule"]: v["entities_evaluated"] for v in items}
        if (snapshots["base_commit"] != base or len(items) != 3 or actual != expected
                or snapshots["previous_targets"]["python-api"][0]["matched_files"] != files):
            raise AssertionError(f"{label}: unexpected coverage\n{out.stdout}")
        for verdict in items:
            bad = verdict["rule"] == failure
            hits = [(f["entity_id"], f["line"]) for f in verdict["findings"]]
            if (verdict["status"] != ("FAIL" if bad else "PASS")
                    or hits != ([(f"{module}:{name}", line)] if bad else [])):
                raise AssertionError(f"{label}: unexpected verdict {verdict}")
        print(f"{label}: {failure or 'PASS'} ({actual})", flush=True)

    def edit(replacement):
        path.write_text(original.replace(header, replacement, 1))

    check("reference")
    edit(header.replace(") ->", ", *, style: str) ->"))
    git(project, "add", f"src/{module}")
    edit(header.replace(") ->", ", *, style: str = 'short') ->"))
    check("optional keyword", 1)
    check("staged required keyword", 1, "api.required_inputs", staged=True)
    parameters, result = header.split(") -> ")
    edit(parameters + "):" + result.split(":", 1)[1])
    check("removed annotation", 1, "api.return_hint")
    edit(header.replace(f"def {name}(", f"def _{name}("))
    check("removed public function", failure="api.removal")
    edit("\n\n" + header)
    check("line shift")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--starlette", type=Path, help="local Starlette Git checkout")
    source.add_argument("--flask", type=Path, help="local Flask Git checkout")
    args = parser.parse_args()
    case = STARLETTE if args.starlette else FLASK if args.flask else FIXTURE
    with tempfile.TemporaryDirectory() as work:
        exercise(Path(work), args.starlette or args.flask, case)
