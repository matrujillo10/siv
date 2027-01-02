"""Check a real upstream change and its parent with one unmodified SIV policy."""
import argparse
import csv
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

import run


PAIRS = json.loads((run.ROOT / "history.json").read_text(encoding="utf-8"))
TRIALS = 5


def snapshot(case, side, module, source):
    expected = case[side]

    def include(path):
        if "path" in case:
            return path == case["path"]
        return module.include(case, path)

    archive = run.fetch(case["repo"], expected, include, source, None)
    if hasattr(module, "render"):
        if run.inputs(source, run.inventory(source)) != expected["chart"]:
            raise ValueError(f"{side}: chart inputs differ from the recorded snapshot")
        module.render(source)
    observed = run.inputs(source, run.inventory(source))
    if any(expected[k] != value for k, value in observed.items()):
        raise ValueError(f"{side}: selected inputs differ from the recorded snapshot")
    return archive


def check(project, module, siv, expected, side, *, fresh):
    full = run.full_scopes(project, expected["files"])
    hits = expected["findings"]
    checks, times = [], []
    for flags, required in (((), full if fresh else None), ((), 0), (("--no-cache",), full)):
        start = time.perf_counter_ns()
        report = siv("run", "--profile", *flags, code=1 if hits else 0)
        times.append(round((time.perf_counter_ns() - start) / 1_000_000, 2))
        scopes = run.check_verdict(report, side, module.RULE, expected["files"],
                                   expected["subjects"], hits, source_file=expected.get("source_file"))
        if required is not None and scopes != required:
            raise AssertionError(f"{side}: extracted {scopes} scopes, expected {required}")
        checks.append(run.outcome(report))
    if not checks[0] == checks[1] == checks[2]:
        raise AssertionError(f"{side}: cached and fresh findings differ")
    return checks[0], times, report["build"]["revision"]


def compare(project, module, case, siv):
    source = project / "source"
    results = []
    for side in ("parent", "change"):
        # Preserve the project's cache but replace all files, including renames and deletions.
        if source.exists():
            shutil.rmtree(source)
        snapshot(case, side, module, source)
        result, _, _ = check(project, module, siv, case[side], side, fresh=side == "parent")
        results.append((result[0], result[1], len(result[2])))
    return results


def replay(case):
    module = run.load(case["lane"])
    with tempfile.TemporaryDirectory() as temp:
        project, env = run.prepare(temp, case["lane"], module, case)
        siv = run.certify(project, env)
        return compare(project, module, case, siv)


def terminal(case, side):
    """Show the human report from a fresh run. Check the same result without caching."""
    module = run.load(case["lane"])
    expected = case[side]
    with tempfile.TemporaryDirectory() as temp:
        project, env = run.prepare(temp, case["lane"], module, case)
        siv = run.certify(project, env)
        snapshot(case, side, module, project / "source")
        result = subprocess.run(["siv", "run"], cwd=project, env=env, stdout=subprocess.PIPE, text=True)
        status = int(bool(expected["findings"]))
        if result.returncode != status:
            raise AssertionError(f"expected exit {status}, saw {result.returncode}\n{result.stdout}")
        check(project, module, siv, expected, side, fresh=False)
        return result.stdout


def measure(name, case):
    """Time independent first runs on each revision. Download each snapshot only once."""
    module = run.load(case["lane"])
    for side in ("parent", "change"):
        expected = case[side]
        with tempfile.TemporaryDirectory() as download:
            source = Path(download) / "selected"
            archive = snapshot(case, side, module, source)
            for trial in range(1, TRIALS + 1):
                with tempfile.TemporaryDirectory() as temp:
                    project, env = run.prepare(temp, case["lane"], module, case)
                    siv = run.certify(project, env)
                    shutil.copytree(source, project / "source")
                    result, times, revision = check(project, module, siv, expected, side, fresh=True)
                    yield (name, side, expected["rev"], trial, archive["archive_files"],
                           expected["files"], result[1], len(result[2]), *times, revision)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("name", nargs="?", choices=PAIRS)
    choice.add_argument("--all", action="store_true", help="download all revision pairs")
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--measure", action="store_true",
                        help="write CSV timings for five fresh projects per revision")
    output.add_argument("--cli", action="store_true", help="show both original CLI reports")
    args = parser.parse_args()
    names = PAIRS if args.all else [args.name]
    if args.measure:
        writer = csv.writer(sys.stdout, lineterminator="\n")
        writer.writerow(("case", "side", "rev", "trial", "archive_files", "files", "subjects",
                         "findings", "first_ms", "repeat_ms", "uncached_ms", "siv"))
        for name in names:
            writer.writerows(measure(name, PAIRS[name]))
        return
    for name in names:
        case = PAIRS[name]
        print(f"{case['repo']} · {run.load(case['lane']).RULE}", flush=True)
        if args.cli:
            for side in ("parent", "change"):
                print(f"\n{side} {case[side]['rev']}\n$ siv run", flush=True)
                print(terminal(case, side), end="")
            continue
        for side, (status, count, found) in zip(("parent", "change"), replay(case), strict=True):
            print(f"  {side} {case[side]['rev'][:12]} · {status} · "
                  f"subjects {count} · findings {found}")
            for key, line in case[side]["findings"]:
                print(f"    {key}, line {line}")


if __name__ == "__main__":
    main()
