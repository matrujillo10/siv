"""Exercise the actual workspace policy in a temporary copy of its manifest inputs."""

from pathlib import Path
import json
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CLI = Path(sys.argv[1]).resolve()


def run(root, expected, *args):
    result = subprocess.run([CLI, "--format", "json", "run", *args], cwd=root,
                            text=True, capture_output=True, check=False)
    report = json.loads(result.stdout)
    failed = {v["rule"] for v in report.get("verdicts", []) if v["status"] == "FAIL"}
    if (result.returncode != int(bool(expected)) or failed != expected
            or report.get("total_invariants") != 3 or report.get("errors")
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


def check(root):
    for glob in ("Cargo.toml", "crates/*/Cargo.toml", "stdlib/*/Cargo.toml"):
        for path in ROOT.glob(glob):
            target = root / path.relative_to(ROOT)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
    shutil.copytree(ROOT / "siv", root / "siv")
    shutil.copytree(ROOT / "stdlib/rulesets/code", root / "stdlib/rulesets/code")
    run(root, set())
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
                           (explained, {"core.ir_present", "arch.no_import_cycles"})]:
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


compare_cargo()
with tempfile.TemporaryDirectory() as directory:
    check(Path(directory))
