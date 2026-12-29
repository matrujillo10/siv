"""Compare four ways to clear the same SQL finding, entirely in a temporary Git repo."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
LAYERS = HERE.parent / "python-layers"
RULE = "arch.queries_in_db"


def demo(root, siv):
    # This example always compares a local working tree, even when run by CI.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "GITHUB_"))}

    def run(*args):
        return subprocess.check_output(args, cwd=root, env=env, text=True)

    for folder in ("app", "policy", "extractor", "siv"):
        shutil.copytree(LAYERS / folder, root / folder, ignore=shutil.ignore_patterns("__pycache__"))
    shutil.copy(HERE / "governance.siv", root / "siv")
    run("git", "init", "-q")
    run("git", "add", ".")
    run("git", "-c", "user.name=Example", "-c", "user.email=example@example.org",
        "-c", "commit.gpgSign=false", "commit", "-qm", "Protect the SQL rule")

    def check(case, code, operation=None):
        report = json.loads(run(siv, "govern", "evaluate", "--against", "HEAD",
                                "--strict-coverage", "--format", "json"))
        status = "PENDING_APPROVAL" if operation else "PASSED"
        requests = {(q["rule"], q["operation"]) for q in report["requests"]}
        expected = {(RULE, operation)} if operation else set()
        if (not report["complete"] or report["validation_exit_code"] != code
                or report["status"] != status or requests != expected):
            raise RuntimeError(f"{case}: unexpected result\n{json.dumps(report, indent=2)}")
        print(f"{case:20} validation={code}  {status}  {operation or ''}".rstrip())

    service = "app/users/service.py"
    rule = "policy/rules/queries_in_db.siv"
    check("Original", 1)
    shutil.copy(LAYERS / "fixed/service.py", root / service)
    check("Fix service", 0)
    run("git", "restore", "--", service)

    path = root / rule
    path.write_text(path.read_text().replace('query.layer == "db"',
                                            'query.layer == "db" or query.layer == "service"'))
    check("Relax rule", 0, "verifier_weakening")
    run("git", "restore", "--", rule)

    exception = root / "siv/exceptions.siv"
    shutil.copy(HERE / "exceptions.siv", exception)
    check("Exempt services", 0, "exceptions")
    exception.unlink()

    run(siv, "baseline", "freeze", "--rule", RULE)
    check("Freeze baseline", 0, "baselines")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("Usage: python3 examples/governance/compare.py ./target/debug/siv")
    with TemporaryDirectory(prefix="siv-example-") as tmp:
        demo(Path(tmp), Path(sys.argv[1]).resolve(strict=True))
