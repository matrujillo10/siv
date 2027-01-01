"""Compare projection on warm Linux release builds with the same synthetic graph.

Example (run once with each shape):
python3 crates/siv-cli/benches/projection.py /tmp/before/siv target/release/siv \
    --shape scatter --nodes 120000 --runs 6
"""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import tempfile
import time


def make_graph(root, n, shape):
    def write(path, text):
        path = root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text.strip() + "\n")

    write("siv/deps.toml", """[rulesets]
rules = { path = "../rules" }
[extractors]
data = { path = "../emit" }""")
    write("siv/runtime.toml", '[extractors.data]\ntargets = ["data"]')
    write("siv/ruleset.siv", "ruleset graph { use g.forward\n use g.reverse }")
    write("siv/binder.siv", """binder graph {
  bind nodes: Raw.Node as M.Node
  bind selected: Raw.Node where v == 1 as M.Selected
  bind relation Raw.Node.link as M.Node.link
}""")
    for directory, model in [("rules", "M"), ("emit", "Raw")]:
        write(directory + "/model.siv", f"""metamodel {model} {{
  entity Node {{ v: Int key: String }}
  subset Selected of Node
  relation Node.link(Node)
}}""")
    write("emit/siv.extractor.toml", """[package]
name = "emit"
version = "1.0.0"
[extractor]
schema = "model.siv"
dependencies = []
command = ["python3", "-I", "-B", "emit.py"]
file_patterns = ["**/*.dat"]
cache_scope = "per_file"
blind_spots = []""")
    write("emit/emit.py", """import json, pathlib, sys
q = json.load(sys.stdin)
print(json.dumps(dict(kind="header", schema_version=1)))
for t in q["targets"]:
    for file in t["files"]:
        path = pathlib.Path(file)
        for line, s in enumerate(path.read_text().splitlines(), 1):
            node, v, *destinations = s.split()
            loc = dict(source_file=str(path.relative_to(q["project_root"])), line=line)
            print(json.dumps(dict(kind="entity", type="Raw.Node", id=node,
                                  attrs=dict(v=int(v), key=node), **loc)))
            for dst in destinations:
                print(json.dumps(dict(kind="relation", name="Raw.Node.link",
                                      **{"from": node, "to": [dst]}, **loc)))""")
    write("rules/siv.ruleset.toml", """[package]
name = "graph"
version = "1.0.0"
[ruleset]
metamodel = "model.siv"
rules = ["all.siv"]""")
    write("rules/r.md", "Exercise both directions, including missing incoming edges.")
    write("rules/all.siv", """rule g.forward on M {
  summary "Each node has an outgoing edge"
  docs "./r.md"
  invariant { for a: Node assert exists b: Node where a.link(b) }
}
rule g.reverse on M {
  summary "Each selected node has an incoming edge"
  docs "./r.md"
  invariant { for a: Selected assert exists b: Node where b.link(a) }
}""")

    def key(i):
        return f"workspace/sample/module/file/endpoint/n{i:06d}"

    (root / "data").mkdir()
    with (root / "data/nodes.dat").open("w") as stream:
        for i in range(n):
            targets = [(i + 1) % n] if shape == "ring" else [
                (191 * i + 17 * j) % n for j in range(1, 2 + i % 2)
            ]
            # Omit one edge to exercise real findings and source locations.
            print(key(i), i % 3, *map(key, targets if i else []), file=stream)


def force_projection(root):
    # This is the disposable graph created below. Keep the extraction and
    # solver caches warm. Older builds have no verification table.
    path = root / ".siv/cache/facts.db"
    with closing(sqlite3.connect(path.as_uri() + "?mode=rw", uri=True)) as db:
        if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='verification'").fetchone():
            db.execute("DELETE FROM verification")
            db.commit()


def measure(root, binary, warm=True):
    command = [binary, "run", "--profile", "--format", "json"]
    with tempfile.TemporaryFile() as output:
        start = time.monotonic()
        child = subprocess.Popen(command, cwd=root, stdout=output)
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
        wall = 1000 * (time.monotonic() - start)
        output.seek(0)
        report = json.load(output)
    if child.returncode != 1 or len(report.get("verdicts", [])) != 2:
        raise RuntimeError(report)
    report.pop("build", None)
    # Solver reuse can differ between the initial and warmed runs. Keep
    # every solver finding and the complete verification verdicts.
    report["l1"].pop("cache_hit", None)
    profile = report.pop("profile")
    if warm and [(e["scopes_extracted"], e["cache_hits"]) for e in profile["extractors"]] != [(0, 1)]:
        raise RuntimeError("Expected a warm extraction cache")
    if (report.pop("projection_skipped", False) or profile.get("projection_skipped")
            or "write_relations" not in profile["binding_ms"]):
        raise RuntimeError("Expected full projection")
    if len(profile["rules"]) != 2 or any(
            r.get("cache_hit") or "violations" not in r.get("sql_ms", {}) for r in profile["rules"]):
        raise RuntimeError("Expected fresh SQL for both rules")
    for verdict in report["verdicts"]:
        if any(b.pop("cache_hit", False) for b in verdict["backends"]):
            raise RuntimeError("Expected fresh backend evidence")
    return (child.returncode, report), dict(
        wall_ms=wall, cpu_ms=1000 * (usage.ru_utime + usage.ru_stime),
        binding_ms=profile["stages"]["binding"],
        relations_ms=profile["binding_ms"]["write_relations"],
        evaluation_ms=profile["stages"]["evaluation"],
        cli_peak_mib=usage.ru_maxrss / 1024,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--nodes", type=int, default=24000)
    parser.add_argument("--shape", choices=["ring", "scatter"], default="ring")
    parser.add_argument("--runs", type=int, default=6)
    args = parser.parse_args()
    if args.nodes < 3 or args.runs < 1:
        parser.error("Use at least three nodes and one measured pair.")
    binaries = [args.reference.resolve(), args.candidate.resolve()]
    samples = [[], []]
    with tempfile.TemporaryDirectory() as tmp:
        project = Path(tmp).resolve()
        make_graph(project, args.nodes, args.shape)
        expected, _ = measure(project, binaries[0], warm=False)
        for rep in range(args.runs):
            for i in [rep % 2, 1 - rep % 2]:
                force_projection(project)
                result, stats = measure(project, binaries[i])
                if result[1]["l1"] != expected[1]["l1"]:
                    raise RuntimeError("L1 results differ. Compare builds with the same solver policy.")
                if result != expected:
                    raise RuntimeError(f"Exit code or report changed with {binaries[i]}")
                samples[i].append(stats)
                print(i, rep, json.dumps(stats), flush=True)
    for binary, rows in zip(binaries, samples):
        print(binary, "median", {k: statistics.median(x[k] for x in rows) for k in rows[0]})


if __name__ == "__main__":
    main()
