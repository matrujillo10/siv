"""Replay two branches, their combined history and a merge without touching the checkout."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent


def exercise(root):
    for name in ("siv", "policy", "extractor", "versions"):
        shutil.copytree(HERE / name, root / name, ignore=shutil.ignore_patterns(".siv", "__pycache__"))

    def siv(*args, code=0):
        p = subprocess.run(["siv", *args, "--format", "json"], cwd=root, capture_output=True, text=True)
        if p.returncode != code:
            raise AssertionError(f"{args} expected {code}, got {p.returncode}\n{p.stdout}\n{p.stderr}")
        return json.loads(p.stdout)

    for package in ("extractor", "policy"):
        siv("certify", package)
    siv("test", "--integration")
    versions = root / "versions"

    def verify(label, *flags, heads=()):
        report = siv("run", *flags, code=1 if heads else 0)
        outcomes = {v["rule"]: v["status"] for v in report["verdicts"]}
        findings = [f for v in report["verdicts"] for f in v["findings"]]
        actual = sorted((f["tuple"], f["source_file"], f["line"]) for f in findings)
        files = {"albums": "versions/02_albums.py", "tags": "versions/03_tags.py"}
        if (outcomes != {"history.one_head": "FAIL" if heads else "PASS", "history.valid_chain": "PASS"}
                or actual != [([name], files[name], 1) for name in heads]):
            raise AssertionError(report)
        print(label, outcomes["history.one_head"], *heads)

    def hide(name):
        path = versions / name
        text = path.read_bytes()
        path.unlink()
        return text

    merge = hide("04_join.py")
    tags = hide("03_tags.py")
    verify("Albums branch")
    albums = hide("02_albums.py")
    (versions / "03_tags.py").write_bytes(tags)
    verify("Tags branch")
    (versions / "02_albums.py").write_bytes(albums)
    verify("Both branches", heads=("albums", "tags"))
    verify("Without cache", "--no-cache", heads=("albums", "tags"))
    (versions / "04_join.py").write_bytes(merge)
    verify("Merge revision")

    bad = versions / "bad.py"
    for data, message in [
        (tags, "duplicate revision"),
        (b'revision = "x"\ndown_revision = load()', "bad.py"),
        (b'revision = "x"\ndown_revision = ("tags", "tags")', "duplicate parent"),
    ]:
        bad.write_bytes(data)
        report = siv("run", code=3)
        if report["phase"] != "extraction" or report.get("verdicts") or message not in report["message"]:
            raise AssertionError(report)
    bad.unlink()
    hide("02_albums.py")
    broken = siv("run", code=3)
    if broken["phase"] != "binding" or broken.get("verdicts") or "albums" not in broken["message"]:
        raise AssertionError(broken)
    print("Duplicate IDs or edges, computed parents and missing parents stopped verification.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory))
