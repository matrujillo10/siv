"""Check the repair, then prove both HTTP operations remain visible without running Django."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent


def check(project, label, expected, *flags):
    result = subprocess.run(["siv", "run", "--format", "json", *flags],
                            cwd=project, text=True, stdout=subprocess.PIPE)
    if result.returncode != int(bool(expected)):
        raise AssertionError(f"{label}: exit {result.returncode}\n{result.stdout}")
    report = json.loads(result.stdout)
    rule, = report["verdicts"]
    actual = sorted((f["source_file"], f["line"], *f["tuple"]) for f in rule["findings"])
    if (rule["rule"] != "reliability.no_io_in_tx" or rule["entities_evaluated"] != 2
            or rule["status"] != ("FAIL" if expected else "PASS") or actual != expected):
        raise AssertionError(rule)
    print(f"{label}: {rule['status']} · 2 transaction/I/O pairs · {len(actual)} findings")


def findings(line):
    return [("app/checkout.py", line, f"app.checkout.ship#tx@{line}", "io:app:urllib.request." + name)
            for name in ("urlopen", "urlopen.read")]


def main():
    with tempfile.TemporaryDirectory() as temp:
        package = Path(temp) / "no-io-in-tx"
        shutil.copytree(HERE.parent, package, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
        project = package / HERE.name
        checkout = project / "app/checkout.py"
        check(project, "Eager argument", findings(8))
        shutil.copyfile(project / "fixed/checkout.py", checkout)
        check(project, "Deferred purchase", [])
        check(project, "Without cache", [], "--no-cache")
        # A disconnected callback would also pass. As a control, follow every path
        # in the repaired program, including those that cross the hook.
        policy = package / "rules/no_io_in_tx.siv"
        original = policy.read_text()
        clause = ", avoiding: AsyncBoundary"
        if original.count(clause) != 1:
            raise AssertionError("Review the control against the current reachability rule")
        policy.write_text(original.replace(clause, ""))
        check(project, "Control including deferred paths", findings(12), "--no-cache")
        policy.write_text(original)
        check(project, "Policy restored", [])

        shutil.copyfile(HERE / "app/checkout.py", checkout)
        check(project, "Original restored", findings(8))


if __name__ == "__main__":
    main()
