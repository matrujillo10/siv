"""Optional independent experiment. Requires Celery but no worker, network or upstream checkout."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

TASK = """from celery import shared_task

@shared_task(name="shop.label")
def label(): pass
"""
START = """import sys
sys.path.insert(0, ".")
from celery import Celery
app = Celery("example", broker="memory://", include=("tasks",))
if sys.argv[1] == "test":
    import tasks.orders
app.loader.import_default_modules()
print("shop.label" in app.tasks)
"""


def probe(name, initializer, expected, mode="worker"):
    with TemporaryDirectory() as root:
        package = Path(root) / "tasks"
        package.mkdir()
        (package / "__init__.py").write_text(initializer)
        (package / "orders.py").write_text(TASK)
        (package / "shipping.py").write_text("from .orders import label\n")
        result = subprocess.check_output(
            [sys.executable, "-IB", "-c", START, mode], cwd=root, text=True
        ).strip()
    if result != str(expected):
        raise AssertionError((name, result, expected))
    print(name, "registered" if expected else "missing")


if __name__ == "__main__":
    export = '__all__ = ["label"]\n'
    direct = "from .orders import label\n"
    probe("Clean startup", "", False)
    probe("Export only", export, False)
    probe("Test ran first", "", True, "test")
    probe("Import only", direct, True)
    probe("Import and export", direct + export, True)
    probe("Two-hop import", "from .shipping import label\n", True)
