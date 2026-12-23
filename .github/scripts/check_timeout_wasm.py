"""Exercise the shipped golden set and a fresh, temporary WASI build."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
GOLDEN = Path("examples/golden-set")
PROJECT = GOLDEN / "project"
PACKAGE = GOLDEN / "packages/timeout-chain"
WASM = "wasm-timeout-checker"
CHECKER = PACKAGE / "backends" / WASM
RULE = "timeout_chain.ordered"
DECL = "declarative:" + RULE


def require(ok, detail):
    if not ok:
        raise RuntimeError(str(detail))


def siv(*args, code=0):
    result = subprocess.run(
        ["siv", "--project", PROJECT, "--format", "json", *args],
        text=True, stdout=subprocess.PIPE, timeout=120,
    )
    require(result.returncode == code, (args, result.returncode, result.stdout))
    return json.loads(result.stdout)


def certify(active):
    report = siv("test-l2", PACKAGE)
    require(report["certified"] and report["l0_passed"], report)
    require(len(report["scenarios"]) == 2, report["scenarios"])
    cases = [(s["name"], s["actual"]) for s in report["scenarios"] if s["passed"]]
    require(sorted(cases) == [("inverted_timeouts", "FAIL"), ("valid_timeouts", "PASS")], cases)
    backend, = report["backends"]
    require(backend["backend_id"] == (WASM if active else DECL), backend)
    require(backend["tier"] == ("differential" if active else "declarative_exact"), backend)
    require(backend["certified"] and backend["scenarios_run"] == 2, backend)
    for key in ("false_positives", "false_negatives", "technical_errors", "semantics_mismatches"):
        require(backend[key] == 0, backend)
    pos = backend["positive_worlds_exercising_guard"]
    neg = backend["negative_worlds_tested"]
    count = backend["differential_worlds_tested"]
    require(pos > 0 and neg > 0, backend)
    require(count >= pos + neg if active else count == 0, backend)
    print(backend["backend_id"], backend["tier"], "scenarios 2/2, differential worlds", count)


def run(tier, status, *, strict=False):
    # Other golden-set rules already have zero coverage, even with a valid chain.
    # Strict runs exit 2 in both cases. Inspect this rule to distinguish them.
    flags = ["--strict-coverage"] if strict else []
    code = 2 if strict else {"PASS": 0, "FAIL": 1}[status]
    result = siv("run", "--static", "--no-cache", *flags, code=code)
    rule, = [v for v in result["verdicts"] if v["rule"] == RULE]
    require(rule["status"] == status and rule["l2_tier"] == tier, rule)
    want = {DECL: "declarative_exact"}
    if tier != "declarative_exact":
        want[WASM] = tier
    backends = rule["backends"]
    require(len(backends) == len(want), rule)
    require({b["backend_id"]: b["l2_tier"] for b in backends} == want, rule)
    require(rule["blocking_no_evidence"] == (status == "NO_EVIDENCE"), rule)
    if status == "NO_EVIDENCE":
        require(rule["entities_evaluated"] == 0, rule)
    else:
        require(all(b["status"] == status for b in backends), rule)
    if strict:
        print(tier, "strict", RULE, status, "evaluated", rule["entities_evaluated"])
    return rule["entities_evaluated"]


def exercise(tier):
    require(run(tier, "PASS") > 0, "valid chain never evaluated")
    require(run(tier, "PASS", strict=True) > 0, "strict check lost the valid chain")
    for name, field in [("worker", "timeout_ms"), ("gateway", "fronts"), ("ingress", "exposes")]:
        path = PROJECT / "topology" / (name + ".json")
        original = path.read_bytes()
        data = json.loads(original)
        if name == "worker":
            data[field] = 3000  # Equal to the gateway, violating strict ordering.
            path.write_text(json.dumps(data))
            run(tier, "FAIL")
        else:
            del data[field]
            path.write_text(json.dumps(data))
            require(run(tier, "PASS") == 0, field)
            run(tier, "NO_EVIDENCE", strict=True)
        path.write_bytes(original)
    print(tier, "valid and tied timeouts, missing fronts and exposes OK")


def check(work):
    for source in (GOLDEN, Path("stdlib/sql")):
        shutil.copytree(ROOT / source, work / source, ignore=shutil.ignore_patterns(".siv", "target"))
    os.chdir(work)
    os.environ["SIV_WASM_CACHE_DIR"] = str(work / "module-cache")
    certify(False)
    exercise("declarative_exact")

    target = work / "guest"
    subprocess.run([
        "cargo", "build", "--locked", "--release", "--target", "wasm32-wasip1",
        "--manifest-path", work / CHECKER / "Cargo.toml", "--target-dir", target,
    ], check=True, cwd=ROOT)
    module = target / "wasm32-wasip1/release" / (WASM + ".wasm")
    shutil.copyfile(module, CHECKER / "checker.wasm")
    run("declarative_exact", "PASS")  # A module alone must stay inactive.

    template = CHECKER / "backend.template.toml"
    manifest = CHECKER / "backend.toml"
    valid = template.read_bytes()
    template.write_text("id = [")
    shutil.copyfile(template, manifest)
    error = siv("test-l2", PACKAGE, code=3)
    require(error["status"] == "ERROR" and "TOML parse error" in error["message"]
            and "backend.toml" in error["message"], error)
    print("malformed template rejected on activation")
    template.write_bytes(valid)
    shutil.copyfile(template, manifest)
    run("uncertified", "PASS")
    print("active checker starts uncertified")
    certify(True)
    exercise("differential")


if __name__ == "__main__":
    for name in ("checker.wasm", "backend.toml"):
        path = ROOT / CHECKER / name
        require(not os.path.lexists(path), f"unexpected generated file: {path}")
    with tempfile.TemporaryDirectory() as directory:
        try:
            check(Path(directory).resolve())
        finally:
            os.chdir(ROOT)
