"""Measure end-to-end CLI latency against a temporary, Git-tracked golden set."""

import argparse
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[3]


def run(binary, project, profile=False):
    command = [binary, "--project", project, "--format", "json", "run"]
    if profile:
        command.append("--profile")
    start = time.monotonic_ns()
    output = subprocess.run(command, stdout=subprocess.PIPE, check=True)
    return (time.monotonic_ns() - start) / 1_000_000, json.loads(output.stdout)


def git(project, *args):
    # Never use the calling worktree's index, even when invoked from a hook.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    subprocess.run(["git", *args], cwd=project, env=env, check=True)


def prepare(root, count, padding):
    dst = root / "examples/golden-set"
    ignore = shutil.ignore_patterns(".siv", "__pycache__")
    shutil.copytree(ROOT / "examples/golden-set", dst, ignore=ignore)
    shutil.copytree(ROOT / "stdlib/sql", root / "stdlib/sql", ignore=ignore)
    project = dst / "project"
    for i in range(count - 3):
        data = dict(kind="Deployment", name=f"w{i}", tier="worker", timeout_ms=1000)
        (project / f"topology/w{i}.json").write_text(json.dumps(data) + " " * padding)
    git(project, "init", "-q")
    git(project, "add", "-f", "--", "topology")
    return project


def measure(root, binaries, runs, count, padding):
    # Each build needs its own warm cache. Switching fingerprint algorithms in
    # the same database would turn each comparison into a cache miss.
    projects = {b: prepare(root / str(i), count, padding) for i, b in enumerate(binaries)}
    original = (projects[binaries[0]] / "topology/worker.json").read_text()
    _, expected = run(binaries[0], projects[binaries[0]])
    for binary in binaries:
        project = projects[binary]
        run(binary, project)
        _, result = run(binary, project, profile=True)
        profile = result.pop("profile")
        print("Warm profile", binary, json.dumps(profile["stages"]),
              "Git fingerprints", sum(e.get("git_fingerprints", 0) for e in profile["extractors"]))
        if result != expected:
            raise RuntimeError("Profiled and reference reports differ")
    for scenario in ("warm", "one-edit", "staged", "cold"):
        samples = {binary: [] for binary in binaries}
        for i in range(runs):
            order = binaries if i % 2 == 0 else reversed(binaries)
            for binary in order:
                project = projects[binary]
                worker = project / "topology/worker.json"
                if scenario == "cold":
                    shutil.rmtree(project / ".siv/cache", ignore_errors=False)
                elif scenario in ("one-edit", "staged"):
                    # Change bytes every time while keeping the same verdict.
                    spaces = (3 if scenario == "staged" else 1) + i % 2
                    worker.write_text(original + " " * spaces)
                    if scenario == "staged":
                        git(project, "add", "-f", "--", "topology/worker.json")
                elapsed, result = run(binary, project)
                if result != expected:
                    raise RuntimeError(f"Unexpected report for {scenario} with {binary}")
                samples[binary].append(elapsed)
        for binary, values in samples.items():
            p95 = sorted(values)[math.ceil(0.95 * runs) - 1]
            print(f"{scenario} {binary} median={statistics.median(values):.2f} ms p95={p95:.2f} ms")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, default=1000)
    parser.add_argument("--padding", type=int, default=0, help="extra bytes per generated file")
    parser.add_argument("--runs", type=int, default=25)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/siv")
    parser.add_argument("--compare", type=Path, help="Optional compatible reference binary")
    options = parser.parse_args()
    if options.files < 3 or options.runs < 1 or options.padding < 0:
        parser.error("use at least 3 files, 1 run and nonnegative padding")
    programs = [options.binary]
    if options.compare:
        programs.insert(0, options.compare)
    with tempfile.TemporaryDirectory() as scratch:
        measure(Path(scratch), programs, options.runs, options.files, options.padding)
