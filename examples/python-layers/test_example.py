"""Run with Python 3.10+, Z3 and the matching source build of SIV on PATH. No application imports or database."""
from pathlib import Path
from shutil import copytree, ignore_patterns
from subprocess import run
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parent


def check(label, expected, *markers):
    result = run(["siv", "--project", str(project), "run"],
                 capture_output=True, text=True)
    report = result.stdout + result.stderr
    if result.returncode != expected or any(marker not in report for marker in markers):
        raise AssertionError(f"{label}: exit {result.returncode}\n{report}")
    print(f"{label}: expected exit {expected}, got {result.returncode}")


if __name__ == "__main__":
    with TemporaryDirectory() as work:
        project = Path(work) / "layers"
        copytree(ROOT, project, ignore=ignore_patterns(".siv", "__pycache__"))
        service = project / "app/users/service.py"
        before = service.read_text()
        check("SQL in service", 1, "[FAIL] arch.queries_in_db", "app/users/service.py:5:",
              "[PASS] arch.module_imports")
        service.write_text((project / "fixed/service.py").read_text())
        check("DB query, direct service call, table join, client and clock", 0,
              "[PASS] arch.queries_in_db", "[PASS] arch.module_imports")
        check("warm cache", 0, "total=2 pass=2")
        for path, extra, rule in [
            ("users/controller.py", 'conn.execute("SELECT 1")', "queries_in_db"),
            ("users/controller.py", "from app.users.db.queries import find_user", "module_imports"),
            ("users/service.py", "from app.sites.db.queries import find_site", "module_imports"),
            ("users/service.py", "import requests", "module_imports"),
            ("users/service.py", "from app.sites.controller import get_site", "module_imports"),
            ("users/db/queries.py", "from app.sites.db.queries import find_site", "module_imports"),
            ("users/db/queries.py", "from app.clients.mail import send_welcome", "module_imports"),
            ("common/clock.py", "from app.users.service import user_profile", "module_imports"),
            ("clients/mail.py", "from app.sites.service import site_name", "module_imports"),
        ]:
            target = project / "app" / path
            clean = target.read_text()
            target.write_text(extra + "\n" + clean)
            check(f"{path} + {extra}", 1, f"[FAIL] arch.{rule}", f"app/{path}:1:", "pass=1 fail=1")
            target.write_text(clean)
        service.write_text(before)
        check("restored violation", 1, "app/users/service.py:5:", "[PASS] arch.module_imports")
