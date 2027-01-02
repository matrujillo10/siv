"""Compare the same transaction policy before and after the repair, without running Django."""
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


def main():
    before = [("app/checkout.py", 8, "app.checkout.ship#tx@8", "io:app:urllib.request." + name)
              for name in ("urlopen", "urlopen.read")]
    with tempfile.TemporaryDirectory() as temp:
        package = Path(temp) / "no-io-in-tx"
        shutil.copytree(HERE.parent, package, ignore=shutil.ignore_patterns(".siv", "__pycache__"))
        project = package / HERE.name
        checkout = project / "app/checkout.py"
        check(project, "Eager argument", before)
        shutil.copyfile(project / "fixed/checkout.py", checkout)
        check(project, "Deferred purchase", [])
        check(project, "Without cache", [], "--no-cache")
        shutil.copyfile(HERE / "app/checkout.py", checkout)
        check(project, "Original restored", before)


if __name__ == "__main__":
    main()
