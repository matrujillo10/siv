"""Check the original ceiling and a moving PR base in a disposable Git project."""
import argparse
import ast
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
STARLETTE = "a82d6354056b4a4e6454d95868677077b7fbb60d"
ENV = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
ENV.update(GIT_ALLOW_PROTOCOL="", GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")


def git(repo, *args):
    return subprocess.check_output(
        ["git", "-C", repo, "-c", f"core.hooksPath={os.devnull}",
         "-c", "user.name=SIV example", "-c", "user.email=example@example.org", *args],
        env=ENV, text=True,
    )


def source(score, name="route"):
    branches = "".join(f"    if n == {i}:\n        return {i}\n" for i in range(score - 1))
    return f"def {name}(n):\n{branches}    return -1\n"


def exercise(project, starlette):
    for directory in ("policy", "extractor", "siv"):
        shutil.copytree(HERE / directory, project / directory,
                        ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    path = project / "src/routing.py"
    path.parent.mkdir()
    original = (git(starlette, "cat-file", "blob", f"{STARLETTE}:starlette/routing.py")
                if starlette else source(15))
    path.write_text(original)
    name = "compile_path" if starlette else "route"
    subject = f"routing.py:{name}"
    baseline = project / "siv/baselines/code.limit.json"

    def siv(*args):
        subprocess.run(["siv", *args], cwd=project, env=ENV, check=True)

    def commit(label):
        git(project, "add", "-f", "src", "policy", "extractor", "siv")
        git(project, "commit", "-qm", label)
        git(project, "update-ref", "refs/remotes/origin/main", "HEAD")
        return git(project, "rev-parse", "HEAD").strip()

    git(project, "init", "-q")
    base = commit("Start with complexity 15")
    siv("check", "--strict")
    siv("certify", "extractor")
    siv("certify", "policy")
    siv("baseline", "freeze", "--rule", "code.limit")
    frozen = baseline.read_bytes()
    saved = json.loads(frozen)
    entry, = saved["entries"]
    expected = {"field": "0.complexity", "values": {entry["fingerprint"]: 15}}
    if entry["tuple"] != [subject] or saved["frozen"] != expected:
        raise AssertionError(saved)
    base = commit("Record the ceiling at 15")

    def check(label, limit, progress="PASS", *, flags=(), score=None, stale=0, new=False):
        result = subprocess.run(["siv", "--format", "json", "run", *flags], env=ENV,
                                cwd=project, text=True, stdout=subprocess.PIPE)
        report = json.loads(result.stdout)
        by_rule = {r["rule"]: r for r in report.get("verdicts", [])}
        statuses = {r: v["status"] for r, v in by_rule.items()}
        if (statuses != {"code.limit": limit, "code.progress": progress}
                or result.returncode != int("FAIL" in statuses.values())
                or report["stale_baseline_entries"] != stale
                or report["snapshots"]["base_commit"] != base):
            raise AssertionError(f"{label}: {result.stdout}")
        current = by_rule["code.limit"]
        if score is not None:
            hits = "findings" if score > 15 else "baselined_findings"
            finding, = current[hits]
            if (finding["fingerprint"] != entry["fingerprint"]
                    or finding["evidence"]["baseline"] != {
                        "field": "f.complexity", "current": score, "frozen": 15}):
                raise AssertionError(finding)
        if new and [f["entity_id"] for f in current["findings"]] != ["routing.py:added_route"]:
            raise AssertionError(current)
        if progress == "FAIL" and [f["entity_id"] for f in by_rule["code.progress"]["findings"]] != [subject]:
            raise AssertionError(by_rule["code.progress"])
        print(f"{label}: limit={limit} progress={progress} stale={stale}", flush=True)
        return report

    check("recorded", "BASELINED", score=15)
    if starlette:
        tree = ast.parse(original)
        fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == name)
        lines = original.splitlines(keepends=True)
        lines.insert(fn.body[0].end_lineno, '    if not path:\n        raise ValueError("empty")\n')
        path.write_text("".join(lines))
        check("extra branch", "FAIL", "FAIL", score=16)
        return

    path.write_text(source(12))
    check("15 to 12", "BASELINED", score=12)
    base = commit("Keep the old ceiling after improving to 12")
    for value in (11, 12, 13, 14, 15, 16):
        path.write_text(source(value))
        check(f"12 to {value}", "FAIL" if value > 15 else "BASELINED",
              "FAIL" if value > 12 else "PASS", score=value)
    siv("baseline", "freeze", "--rule", "code.limit", "--allow-grow")
    if baseline.read_bytes() != frozen:
        raise AssertionError("an overrun advanced the recorded ceiling")

    # The candidate still scores 16. A waiver on the ordinary limit cannot
    # authorize the increase or rewrite the recorded value.
    exception = project / "siv/exceptions.siv"
    exception.write_text(
        'exceptions budget {\n'
        f'  except known on code.limit fingerprint "{entry["fingerprint"]}" '
        'because "Allow the legacy route to exceed its ceiling"\n'
        '}\n'
    )
    report = check("ordinary exception at 16", "PASS", "FAIL")
    if report["exempted_violations"] != 1 or baseline.read_bytes() != frozen:
        raise AssertionError("the waiver must match once and preserve the original ceiling")
    exception.unlink()

    path.write_text(source(13))
    git(project, "add", "src")
    path.write_text(source(12))
    check("local fix", "BASELINED", score=12)
    baseline.unlink()
    check("staged source and baseline", "BASELINED", "FAIL", flags=("--staged",), score=13)
    baseline.write_bytes(frozen)
    path.write_text(source(12) + source(11, "added_route"))
    check("new function", "FAIL", score=12, new=True)
    path.unlink()
    check("deleted function", "FAIL", stale=1)
    path.write_text(source(10))
    check("fixed, awaiting cleanup", "FAIL", stale=1)
    check("fixed, stale permitted", "PASS", flags=("--allow-stale",), stale=1)
    base = commit("Simulate a resolved function with an unpruned entry")
    path.write_text(source(13))
    check("10 to 13", "BASELINED", "FAIL", score=13)
    check("10 to 13 uncached", "BASELINED", "FAIL", score=13, flags=("--no-cache",))
    path.write_text(source(10))
    siv("baseline", "prune", "--rule", "code.limit")
    if baseline.exists():
        raise AssertionError("the last stale entry was not removed")
    check("fixed and pruned", "PASS")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--starlette", type=Path, help="local Git repository at the pinned revision")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        exercise(Path(scratch), options.starlette)
