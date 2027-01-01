"""Measure end-to-end CLI latency against a temporary, Git-tracked golden set."""

import argparse
import hashlib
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


def tree_rss_kib(pid, preexisting):
    # Follow parent ids because extractors can run in separate process groups.
    children, rss = {}, {}
    for entry in os.listdir("/proc"):
        if not entry.isdecimal() or (entry in preexisting and int(entry) != pid):
            continue
        path = Path("/proc") / entry / "stat"
        try:
            # Skip PID and the parenthesized process name, which can contain spaces.
            fields = path.read_bytes().rsplit(b") ", 1)[1].split()
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        current = int(entry)
        children.setdefault(int(fields[1]), []).append(current)  # field 4: PPID
        rss[current] = int(fields[21])  # field 24: resident pages
    pending, seen = [pid], set()
    while pending:
        current = pending.pop()
        if current not in seen:
            seen.add(current)
            pending.extend(children.get(current, []))
    return sum(rss.get(p, 0) for p in seen) * os.sysconf("SC_PAGE_SIZE") / 1024


def git_env():
    # Neither Git nor SIV should inherit the invoking hook's index or worktree.
    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def run(binary, project, profile=False, uncached=False, memory=False, staged=False):
    command = [binary, "--project", project, "--format", "json", "run"]
    env = git_env()
    if staged:
        command.append("--staged")
    if profile:
        command.append("--profile")
    if uncached:
        command.append("--no-cache")
    if memory:
        # Measure separately so polling can't distort the latency distribution.
        # A full stat scan can take longer than a warm run on busy hosts.
        # Processes already alive before launch cannot be the child's descendants.
        preexisting = set(os.listdir("/proc"))
        with tempfile.TemporaryFile() as output, subprocess.Popen(command, stdout=output, env=env) as child:
            peak = 0
            while child.poll() is None:
                peak = max(peak, tree_rss_kib(child.pid, preexisting))
                time.sleep(0.005)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, command)
            if not peak:
                raise RuntimeError("No process-tree RSS samples collected")
            output.seek(0)
            return peak / 1024, json.load(output)
    start = time.monotonic_ns()
    output = subprocess.run(command, stdout=subprocess.PIPE, check=True, env=env)
    return (time.monotonic_ns() - start) / 1_000_000, json.loads(output.stdout)


def git(project, *args):
    return subprocess.check_output(
        ["git", *args], cwd=project, env=git_env(), text=True
    ).strip()


def prepare(root, count, padding, *, staged=False):
    dst = root / "examples/golden-set"
    ignore = shutil.ignore_patterns(".siv", "__pycache__", "target")
    shutil.copytree(ROOT / "examples/golden-set", dst, ignore=ignore)
    shutil.copytree(ROOT / "stdlib/sql", root / "stdlib/sql", ignore=ignore)
    project = dst / "project"
    for i in range(count - 3):
        data = dict(kind="Deployment", name=f"w{i}", tier="worker", timeout_ms=1000)
        (project / f"topology/w{i}.json").write_text(json.dumps(data) + " " * padding)
    if staged:
        # The mixed golden set also has manual ingest schemas. An index cannot
        # provide those facts. Time just the self-contained timeout policy.
        shutil.rmtree(project / "siv/ingest")
        (project / "siv/ruleset.siv").write_text("ruleset acme_billing { use timeout_chain.ordered }\n")
        (project / "siv/binder.siv").write_text('binder acme_billing { import "../services/*/siv.binder.siv" }\n')
        git(root, "init", "-q")
        git(root, "add", "-f", "--", ".")
    else:
        git(project, "init", "-q")
        git(project, "add", "-f", "--", "topology")
    return project


def prepare_index(binary, project, worker, original, iteration):
    worker.write_text(original + " " * (1 + iteration % 2))
    git(project, "add", "-f", "--", "topology/worker.json")
    staged_tree = git(project, "write-tree")
    broken = dict(json.loads(original), timeout_ms=99000)
    worker.write_text(json.dumps(broken))
    if iteration == 0:
        # Prove the two versions give different answers outside the timed run.
        proc = subprocess.run(
            [binary, "--project", project, "--format", "json", "run", "--no-cache"],
            stdout=subprocess.PIPE, env=git_env(),
        )
        if proc.returncode != 1 or [
            v["rule"] for v in json.loads(proc.stdout)["verdicts"] if v["status"] == "FAIL"
        ] != ["timeout_chain.ordered"]:
            raise RuntimeError("The unstaged timeout control must fail")
    return staged_tree


def identify(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    print(path, "sha256", digest.hexdigest())


def comparable(report):
    # Older binaries omit the completion marker. All successful runs here
    # must provide the full list of verdicts, including the reference run.
    version = report.get("schema_version")
    if version not in (2, 3) or "verdicts" not in report:
        raise RuntimeError("Expected a v2 or v3 verification report")
    if report.get("status", "completed" if version == 2 else None) != "completed":
        raise RuntimeError("Expected a completed verification")
    comparable = {k: v for k, v in report.items() if k not in ("build", "status", "schema_version")}
    comparable.pop("projection_skipped", None)
    comparable["verdicts"] = [
        dict(v, backends=[{k: x for k, x in b.items() if k != "cache_hit"}
                          for b in v["backends"]])
        for v in report["verdicts"]
    ]
    # Evidence provenance varies by design between warm and uncached runs.
    if "l1" in comparable:
        comparable["l1"] = {k: v for k, v in report["l1"].items() if k != "cache_hit"}
    return comparable


def check(result, expected, label):
    if comparable(result) != comparable(expected):
        raise RuntimeError(f"Unexpected report for {label}")


def reverse_rules(project):
    path = project / "siv/ruleset.siv"
    lines = path.read_text().splitlines(keepends=True)
    uses = [line for line in lines if line.strip().startswith("use ")]
    if len(uses) < 2:
        raise RuntimeError("Rule order control needs at least two use declarations")
    path.write_text("".join(
        uses.pop() if line.strip().startswith("use ") else line for line in lines
    ))


def profile_order(binary, project, expected, order, l1):
    # Changing rule order can miss the L1 cache while reusing all verdicts.
    # Prime this order before measuring reuse. Only a fresh evaluation can
    # show which rule paid the shared setup cost.
    for mode in ("Prime", "Warm", "Uncached"):
        _, result = run(binary, project, profile=mode != "Prime", uncached=mode == "Uncached")
        profile = result.pop("profile", None)
        rules = [v["rule"] for v in result["verdicts"]]
        if order == "reverse":
            result["verdicts"].reverse()
        check(result, expected, f"{mode} {order} with {binary}")
        if mode == "Prime":
            continue
        if mode == "Uncached":
            traces = [r["rule"] for r in profile["rules"] if r.get("sql_ms") and not r.get("cache_hit")]
            if traces != rules or not traces or profile.get("projection_skipped"):
                raise RuntimeError(f"Expected live SQL for {rules} in {order} order, got {traces}")
            queries = profile.pop("solver_queries", "unavailable")
            if l1:
                print("Solver", binary, order, "scope", result["l1"]["scope"], json.dumps(queries))
        elif profile.get("l1_cache_hit") is False:
            raise RuntimeError(f"L1 was not warm for {order} with {binary}")
        print(mode, "profile", binary, order, json.dumps(profile))


def measure(root, binaries, runs, count, padding, memory, l1, staged):
    print(f"files={count} padding={padding} runs={runs}")
    for binary in binaries:
        identify(binary)
        identify(binary.with_name("siv-extract-sql"))
    print(subprocess.check_output(["z3", "--version"], text=True).strip())
    # Each build needs its own warm cache. Switching fingerprint algorithms in
    # the same database would turn each comparison into a cache miss.
    projects = {b: prepare(root / str(i), count, padding) for i, b in enumerate(binaries)}
    originals = {name: (projects[binaries[0]] / "topology" / name).read_text()
                 for name in ("worker.json", "gateway.json", "ingress.json")}
    _, expected = run(binaries[0], projects[binaries[0]])
    for binary in binaries:
        project = projects[binary]
        profile_order(binary, project, expected, "forward", l1)
        reverse_rules(project)
        profile_order(binary, project, expected, "reverse", l1)
        reverse_rules(project)
        check(run(binary, project)[1], expected, f"restore order with {binary}")
    scenarios = ["warm", "one-edit", "worktree-after-add", "multi-edit", "rule-order", "cold"]
    if staged:
        scenarios.append("index")
    for scenario in scenarios:
        if scenario == "index":
            projects = {b: prepare(root / f"index-{i}", count, padding, staged=True)
                        for i, b in enumerate(binaries)}
            _, expected = run(binaries[0], projects[binaries[0]], uncached=True)
        samples = {binary: [] for binary in binaries}
        for i in range(runs + int(memory)):
            order = binaries if i % 2 == 0 else reversed(binaries)
            for binary in order:
                project = projects[binary]
                if scenario == "index":
                    worker = project / "topology/worker.json"
                    tree = prepare_index(binary, project, worker, originals["worker.json"], i)
                elif scenario == "cold":
                    shutil.rmtree(project / ".siv/cache", ignore_errors=False)
                elif scenario == "rule-order":
                    reverse_rules(project)
                elif scenario != "warm":
                    # Change bytes every time while keeping the same verdict.
                    spaces = {"one-edit": 1, "worktree-after-add": 3, "multi-edit": 5}[scenario] + i % 2
                    for name, original in originals.items():
                        if name == "worker.json" or scenario == "multi-edit":
                            (project / "topology" / name).write_text(original + " " * spaces)
                    if scenario == "worktree-after-add":
                        git(project, "add", "-f", "--", "topology/worker.json")
                sample, result = run(binary, project, memory=i == runs, staged=scenario == "index")
                if scenario == "warm" and result.get("l1", {}).get("cache_hit") is False:
                    raise RuntimeError(f"Unexpected L1 miss in warm sample with {binary}")
                if scenario == "index":
                    if result.pop("snapshots")["staged_tree"] != tree or git(project, "write-tree") != tree:
                        raise RuntimeError("Unexpected index snapshot")
                    if json.loads(worker.read_text())["timeout_ms"] != 99000:
                        raise RuntimeError("SIV changed the unstaged timeout")
                if scenario == "rule-order" and i % 2 == 0:
                    result["verdicts"].reverse()
                    if i == runs + int(memory) - 1:
                        reverse_rules(project)
                check(result, expected, f"{scenario} with {binary}")
                if i == runs:
                    print(f"{scenario} {binary} sampled peak tree RSS={sample:.2f} MiB")
                else:
                    samples[binary].append(sample)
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
    parser.add_argument("--memory", action="store_true", help="Sample process tree RSS on Linux")
    parser.add_argument("--l1", action="store_true", help="Print Z3 queries for both uncached rule orders")
    parser.add_argument("--staged", action="store_true", help="Also time a full index snapshot using the timeout policy")
    options = parser.parse_args()
    if options.memory and not Path("/proc/self/stat").is_file():
        parser.error("--memory needs Linux /proc")
    if options.files < 3 or options.runs < 1 or options.padding < 0:
        parser.error("use at least 3 files, 1 run and nonnegative padding")
    programs = [options.binary.resolve()]
    if options.compare:
        if options.compare.resolve() == programs[0]:
            parser.error("--compare must use a different binary")
        programs.insert(0, options.compare.resolve())
    with tempfile.TemporaryDirectory() as scratch:
        measure(Path(scratch), programs, options.runs, options.files, options.padding,
                options.memory, options.l1, options.staged)
