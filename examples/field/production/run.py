"""Exercise seven gallery rules in a disposable repository. Requires source SIV and its SQL companion, Z3, Git and Python 3.12."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
JOB = "app/jobs/export.py"
TILE = "app/widgets/Tile.tsx"
SUBJECTS = {
    "release.pool": 2, "release.timeout": 1, "release.lease": 1,
    "release.batch_reads": 2, "release.test": 3, "release.story": 2,
    "release.album_reference": 1,
}


def exercise(repo):
    # Mirror the relative dependency path of this checkout, including the SQL package.
    root = repo / "examples/field/production"
    sql = Path("../../../stdlib/sql")
    shutil.copytree(HERE.parents[2] / "stdlib/sql", repo / "stdlib/sql",
                    ignore=shutil.ignore_patterns(".siv", "target", "__pycache__"))
    for name in ("policy", "workers", "ui", "app", "siv"):
        shutil.copytree(HERE / name, root / name, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL="")

    def git(*args):
        return subprocess.check_output(
            ["git", "-c", f"core.hooksPath={os.devnull}", *args], cwd=root, env=env,
        )

    def siv(*args, code=0):
        cmd = ["siv", *args, "--format", "json"]
        proc = subprocess.run(cmd, cwd=root, env=env, text=True, stdout=subprocess.PIPE)
        if proc.returncode != code:
            raise AssertionError(f"{args} exited {proc.returncode}, expected {code}\n{proc.stdout}")
        return json.loads(proc.stdout)

    def verify(label, failures=None, *, debt=1, stale=0, flags=()):
        expected = failures or {}
        report = siv("run", "--profile", *flags, code=int(bool(expected or stale)))
        by_rule = {row["rule"]: row for row in report["verdicts"]}
        matches, = report["exception_usage"]
        exempt, = report["exempted_findings"]
        hits = {name: [tuple(f["tuple"]) for f in row["findings"]]
                for name, row in by_rule.items() if row["findings"]}
        frozen = by_rule["release.test"].get("baselined_findings", [])
        failed = set(expected) | ({"release.test"} if stale else set())
        statuses = {name: "PASS" for name in SUBJECTS}
        if debt:
            statuses["release.test"] = "BASELINED"
        for name in failed:
            statuses[name] = "FAIL"
        if ({name: row["status"] for name, row in by_rule.items()} != statuses or hits != expected
                or report["l1"]["status"] != "pass"
                or report["failed"] != len(failed) or report["errors"]
                or report["stale_baseline_entries"] != stale
                or report["baselined_findings"] != debt
                or [f["entity_id"] for f in frozen] != [TILE] * debt
                or exempt["finding"]["entity_id"] != "app/widgets/PrintLayout.tsx"
                or exempt["finding"]["rule"] != "release.story"
                or matches["name"] != "internal_view" or matches["matched_violations"] != 1
                or not matches["conclusive"]):
            raise AssertionError(f"{label}: {report}")
        counts = [p["scopes_extracted"] for p in report["profile"]["extractors"]]
        message = "stale baseline" if stale else ", ".join(hits) or "no new findings"
        print(f"{label:<29} exit {report['exit_code']} · {sum(counts)} extracted · "
              f"{debt} baselined · 1 exempt · {message}")
        for row in by_rule.values():
            for f in row["findings"]:
                print(f"  {f['rule']} at {f['source_file']}:{f['line']} · {' → '.join(f['tuple'])}")
        return report

    git("init", "-q", "--template=", str(repo))
    if siv("check", "--strict")["rules_checked"] != len(SUBJECTS):
        raise AssertionError("Missing rule")
    for pkg in ("policy", "workers", "ui", sql):
        if not siv("certify", pkg)["certified"]:
            raise AssertionError(f"Certification failed for {pkg}")
    cases = siv("test", "--integration")["cases"]
    if sorted(c["case"] for c in cases) != ["healthy.toml", "misrouted.toml"]:
        raise AssertionError("Expected both integration cases")
    print("Certified the policy and three extractors. Integration cases matched.")
    raw = verify("Before accepting debt", {"release.test": [(TILE,)]}, debt=0)
    if {v["rule"]: v["entities_evaluated"] for v in raw["verdicts"]} != SUBJECTS:
        raise AssertionError("Unexpected coverage in the original project")
    # Review this single known violation before allowing it in the throwaway project.
    siv("baseline", "freeze", "--rule", "release.test")
    git("add", "app", "siv", "policy", "workers", "ui", str(sql))
    warm = verify("Same source, accepted debt")
    if not warm["projection_skipped"] or not warm["profile"]["l1_cache_hit"]:
        raise AssertionError("Expected SIV to reapply debt to cached results")

    pools = root / "app/pools.toml"
    old = pools.read_text()
    pools.write_text(old.replace("limit_s = 30", "limit_s = 20"))
    config = verify("Shorten the pool deadline", {"release.timeout": [(JOB,)]})
    if sum(p["scopes_extracted"] for p in config["profile"]["extractors"]) != 1:
        raise AssertionError("The deployment change should leave all other inputs cached")
    pools.write_text(old)
    verify("Restore the pool")

    job = root / JOB
    original = job.read_text()
    job.write_text(original.replace("records[key]", "lookup(db, key)"))
    regression = {"release.batch_reads": [(JOB + "#loop:12:4", JOB + "#read:7:11")]}
    verify("Read via a helper", regression)
    verify("Replay without cache", regression, flags=("--no-cache",))
    git("add", JOB)
    index = git("write-tree")
    job.write_text(original)
    verify("Repair only the worktree")
    verify("Check the staged change", regression, flags=("--staged",))
    if git("write-tree") != index:
        raise AssertionError("Verification changed the index")
    git("add", JOB)

    job.write_text(original.replace("TIMEOUT_S = 20", 'TIMEOUT_S = "20"'))
    error = siv("run", code=3)
    if (error["phase"] != "extraction" or error.get("verdicts")
            or not any(JOB + ":2:" in d["message"] for d in error["diagnostics"])):
        raise AssertionError(error)
    print("Malformed timeout            exit 3 · stopped before rule evaluation")
    job.write_text(original)

    schema = root / "app/schema/001_gallery.sql"
    ddl = schema.read_text()
    schema.write_text(ddl.replace(" REFERENCES albums(id)", ""))
    orphan = {"release.album_reference": [("sql:public.photos.album_id",)]}
    verify("Drop the optional FK", orphan)
    schema.write_text(ddl)
    verify("Restore the reference")

    drawer = root / "app/widgets/Drawer.tsx"
    drawer.write_text("export function Drawer() { return <div /> }\n")
    new = [("app/widgets/Drawer.tsx",)]
    verify("Add an untested component", {"release.test": new, "release.story": new})
    drawer.unlink()
    (root / "app/widgets/Tile.test.tsx").write_text(
        'import { Tile } from "./Tile"\nimport { expect, test } from "vitest"\n'
        'test("caption", () => expect(Tile({title: "Noon"}).props.children).toBe("Noon"))\n'
    )
    verify("Repair the original debt", debt=0, stale=1)
    siv("baseline", "prune", "--rule", "release.test")
    verify("Prune the stale entry", debt=0)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        exercise(Path(work))
