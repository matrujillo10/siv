"""Exercise the actual workspace policy in a temporary copy of its manifest inputs."""

from pathlib import Path
import json
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CLI = Path(sys.argv[1]).resolve()


def run(root, expected, *args, total=4):
    result = subprocess.run([CLI, "--format", "json", "run", *args], cwd=root,
                            text=True, capture_output=True, check=False)
    report = json.loads(result.stdout)
    failed = {v["rule"] for v in report.get("verdicts", []) if v["status"] == "FAIL"}
    if (result.returncode != int(bool(expected)) or failed != expected
            or report.get("total_invariants") != total or report.get("errors")
            or report.get("no_evidence") or report.get("skipped")):
        raise AssertionError((result.stderr, report))
    print("expected", sorted(expected) or "all pass")
    return report


def compare_cargo():
    from cargo.extract import member_graph

    manifests = {path.relative_to(ROOT): path for pattern in (
        "Cargo.toml", "crates/*/Cargo.toml", "stdlib/*/Cargo.toml"
    ) for path in ROOT.glob(pattern)}
    names, edges = member_graph(manifests)
    packages = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
    ))["packages"]
    expected = {(p["name"], d["name"]) for p in packages for d in p["dependencies"]
                if d["kind"] != "dev" and d.get("path")}
    if set(names) != {p["name"] for p in packages} or edges != expected:
        raise AssertionError(("Cargo workspace mismatch", edges ^ expected))
    print(f"Cargo metadata agrees on {len(names)} packages and {len(edges)} edges")
    return sum(p["name"].startswith("siv-extract-") for p in packages)


def check_opaque_cache(root):
    """Exercise an opt-in subprocess over the real Workspace.Crate.depends projection."""
    package = root / "siv/architecture"
    backend = package / "backends/graph"
    backend.mkdir(parents=True)
    with (package / "contracts.siv").open("a") as stream:
        stream.write('''
opaque rule core.ir_downstream on Workspace {
  summary "The CLI must transitively depend on the IR"
  docs "README.md"
  reason "Exercise reachability in a standalone checker"
}
''')
    ruleset = root / "siv/ruleset.siv"
    ruleset.write_text(ruleset.read_text().replace("}", "  use core.ir_downstream\n}"))
    (backend / "backend.toml").write_text('''
id = "graph"
rule = "core.ir_downstream"
kind = "formal"
command = ["python3", "-I", "-B", "check.py"]
regime = "exact_static"
cacheable = true
''')
    checker = backend / "check.py"
    checker.write_text('''import json, sys
data = json.load(sys.stdin)
edges = [(r["from"], r["to"]) for r in data["relations"]]
seen, todo = set(), ["siv-cli"]
while todo:
    current = todo.pop()
    if current not in seen:
        seen.add(current)
        todo.extend(dst for src, dst in edges if src == current)
ok = "siv-ir" in seen
if not ok:
    print(json.dumps({"kind": "finding", "entity_id": "siv-cli", "message": "IR dependency missing"}))
print(json.dumps({"kind": "done", "status": "pass" if ok else "fail"}))
''')
    def verify(failed, hit, *flags):
        report = run(root, {"core.ir_downstream"} if failed else set(), *flags, total=5)
        verdict = next(v for v in report["verdicts"] if v["rule"] == "core.ir_downstream")
        if report["projection_skipped"] != hit or verdict["backends"][0]["cache_hit"] != hit:
            raise AssertionError(report)
        print("opaque", verdict["status"], "cached" if hit else "fresh")
        return verdict.get("findings", [])

    verify(False, False)
    verify(False, True)
    checker.write_text(checker.read_text().replace('"siv-ir"', '"missing-crate"'))
    fresh = verify(True, False)
    warm = verify(True, True)
    bypass = verify(True, False, "--no-cache")
    if not fresh or fresh != warm or fresh != bypass:
        raise AssertionError("Different opaque findings")


def check(root, extractor_count):
    for glob in ("Cargo.toml", "crates/*/Cargo.toml", "stdlib/*/Cargo.toml"):
        for path in ROOT.glob(glob):
            target = root / path.relative_to(ROOT)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
    shutil.copytree(ROOT / "siv", root / "siv")
    shutil.copytree(ROOT / "stdlib/rulesets/code", root / "stdlib/rulesets/code")
    run(root, set())
    run(root, set())
    sql = root / "stdlib/sql/Cargo.toml"
    manifest = sql.read_text()
    sql.write_text(manifest.replace("siv-extractor-sdk.workspace = true", ""))
    missing = run(root, {"core.extractors_use_sdk"})
    entry = next(v for v in missing["verdicts"] if v["rule"] == "core.extractors_use_sdk")
    if (entry["entities_evaluated"] != extractor_count
            or [f["entity_id"] for f in entry["findings"]] != ["siv-extract-sql"]):
        raise AssertionError("The missing SDK edge should implicate exactly the SQL extractor")
    sql.write_text(manifest)
    run(root, set())
    ir = root / "crates/siv-ir/Cargo.toml"
    original = ir.read_text()
    # An independent leaf gives a forbidden edge without a cycle.
    ir.write_text(original + '\n[build-dependencies]\nhelper = { package = "siv-process", path = "../siv-process" }\n')
    single = run(root, {"core.ir_is_a_leaf"})
    explained = run(root, {"core.ir_is_a_leaf"}, "--explain")
    rule = next(v for v in explained["verdicts"] if v["rule"] == "core.ir_is_a_leaf")
    finding, = rule["findings"]
    quantifier, = finding.pop("evidence")["quantifiers"]
    if quantifier["matches"] != [{"entity_id": "siv-process"}]:
        raise AssertionError(("wrong dependency witness", quantifier))
    for result, reused in [(single, {"core.ir_present"}),
                           (explained, {"core.ir_present", "core.extractors_use_sdk", "arch.no_import_cycles"})]:
        for entry in result["verdicts"]:
            backend, = entry["backends"]
            if backend.pop("cache_hit") != (entry["rule"] in reused):
                raise AssertionError(("wrong reuse while explaining", entry["rule"], reused))
    if single["verdicts"] != explained["verdicts"]:
        raise AssertionError("Explanation changed the violation")

    ir.write_text(original + '\nsiv-lang.workspace = true\n')
    failures = {"core.ir_is_a_leaf", "arch.no_import_cycles"}
    changed = run(root, failures)
    cached = run(root, failures)
    fresh = run(root, failures, "--no-cache")
    if not cached["projection_skipped"] or fresh["projection_skipped"]:
        raise AssertionError("Expected warm projection reuse and a forced fresh projection")
    for report, expected in [(changed, None), (cached, True), (fresh, False)]:
        for verdict in report["verdicts"]:
            for backend in verdict["backends"]:
                hit = backend.pop("cache_hit")
                print(verdict["rule"], "reused" if hit else "evaluated")
                # Only the edge relation changed. The package inventory is intact.
                want = (verdict["rule"] == "core.ir_present") if expected is None else expected
                if hit != want:
                    raise AssertionError((verdict["rule"], hit, want))
    if not (changed["verdicts"] == cached["verdicts"] == fresh["verdicts"]):
        raise AssertionError("Different cached and fresh evidence")
    ir.write_text(original)
    run(root, set())
    check_opaque_cache(root)


with tempfile.TemporaryDirectory() as directory:
    check(Path(directory), compare_cargo())
