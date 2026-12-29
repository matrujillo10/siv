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


def prepare(root, count):
    dst = root / "examples/golden-set"
    ignore = shutil.ignore_patterns(".siv", "__pycache__")
    shutil.copytree(ROOT / "examples/golden-set", dst, ignore=ignore)
    shutil.copytree(ROOT / "stdlib/sql", root / "stdlib/sql", ignore=ignore)
    project = dst / "project"
    for i in range(count - 3):
        data = dict(kind="Deployment", name=f"w{i}", tier="worker", timeout_ms=1000)
        (project / f"topology/w{i}.json").write_text(json.dumps(data))
    # Never use the calling worktree's index, even when invoked from a hook.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    for args in (["init", "-q"], ["add", "-f", "--", "topology"]):
        subprocess.run(["git", *args], cwd=project, env=env, check=True)
    return project


def measure(project, binaries, runs):
    worker = project / "topology/worker.json"
    text = worker.read_text()
    _, expected = run(binaries[0], project)
    _, result = run(binaries[-1], project, profile=True)
    print("Warm profile", json.dumps(result.pop("profile")["stages"]))
    if result != expected:
        raise RuntimeError("Profiled and reference reports differ")
    for scenario in ("warm", "one-edit", "cold"):
        samples = {binary: [] for binary in binaries}
        for i in range(runs):
            order = binaries if i % 2 == 0 else reversed(binaries)
            for j, binary in enumerate(order):
                if scenario == "cold":
                    shutil.rmtree(project / ".siv/cache", ignore_errors=False)
                elif scenario == "one-edit":
                    # Change bytes on every invocation without changing the verdict.
                    worker.write_text(text + " " * (1 + (i * len(binaries) + j) % 2))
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
    parser.add_argument("--runs", type=int, default=25)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/siv")
    parser.add_argument("--compare", type=Path, help="Optional compatible reference binary")
    options = parser.parse_args()
    if options.files < 3 or options.runs < 1:
        parser.error("use at least 3 files and 1 run")
    programs = [options.binary]
    if options.compare:
        programs.insert(0, options.compare)
    with tempfile.TemporaryDirectory() as scratch:
        measure(prepare(Path(scratch), options.files), programs, options.runs)
