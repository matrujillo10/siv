"""Exercise one SIV policy against a local fixture or a pinned GitHub source archive."""
import argparse
import csv
import gzip
import hashlib
import http.client
import json
import os
import runpy
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path, PurePosixPath
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parent
LANES = ("go", "python", "rust", "typescript", "java", "rust-cycles")


def select(stream, dest, rev, include):
    """Read regular files only. Never unpack links, repository metadata or permissions."""
    files = size = 0
    with gzip.GzipFile(fileobj=stream) as decoded, tarfile.open(
        fileobj=decoded, mode="r|", bufsize=1024 * 1024,
    ) as archive:
        if len(rev) != 40 or archive.pax_headers.get("comment") != rev:
            raise ValueError("Archive revision does not match the requested commit")
        root = None
        for entry in archive:
            if not entry.isfile():
                continue
            files += 1
            size += entry.size
            path = PurePosixPath(entry.name)
            if (path.is_absolute() or len(path.parts) < 2 or ".." in path.parts
                    or "\\" in entry.name or ":" in entry.name):
                raise ValueError(f"Invalid path: {entry.name!r}")
            root = root or path.parts[0]
            if path.parts[0] != root:
                raise ValueError("Expected one repository root")
            relative = path.relative_to(root)
            if ".git" in relative.parts or not include(relative.as_posix()):
                continue
            out = dest / relative
            out.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(entry) as src, out.open("xb") as output:
                shutil.copyfileobj(src, output)
        # Consume the gzip trailer too. Never time a partially downloaded snapshot.
        while decoded.read(1024 * 1024):
            pass
    return {"archive_files": files, "archive_bytes": size}


def fetch(repo, case, include, original, archive):
    rev = case["rev"]
    if archive:
        with archive.open("rb") as stream:
            return select(stream, original, rev, include)
    url = f"https://codeload.github.com/{repo}/tar.gz/{rev}"
    for attempt in range(3):
        try:
            with urllib.request.urlopen(url, timeout=120) as stream:
                return select(stream, original, rev, include)
        except (urllib.error.URLError, http.client.IncompleteRead, TimeoutError,
                EOFError, tarfile.ReadError, ConnectionError):
            if attempt == 2:
                raise
            if original.exists():
                shutil.rmtree(original)


def inventory(source):
    return {path.relative_to(source).as_posix(): hashlib.sha256(path.read_bytes()).digest()
            for path in source.rglob("*") if path.is_file()}


def inputs(source, hashes):
    digest = hashlib.sha256()
    for name, sha in sorted(hashes.items()):
        digest.update(name.encode() + b"\0" + sha)
    size = sum((source / name).stat().st_size for name in hashes)
    return {"files": len(hashes), "bytes": size, "sha256": digest.hexdigest()}


def check_snapshot(summary):
    with (ROOT / "measurements.csv").open(encoding="utf-8", newline="") as stream:
        expected, = [row for row in csv.DictReader(stream)
                     if (row["lane"], row["repo"]) == (summary["lane"], summary["repo"])]
    for key in ("rev", "files", "bytes", "sha256"):
        if str(summary[key]) != expected[key]:
            raise ValueError(f"{summary['repo']}: selected input {key} differs from the study")


def packages(project):
    """Locate the extractor and ruleset from this example's path dependencies."""
    deps = tomllib.loads((project / "siv/deps.toml").read_text(encoding="utf-8"))
    for key in ("extractors", "rulesets"):
        dep, = deps[key].values()
        yield (project / "siv" / dep["path"]).resolve()


def prepare(temp, lane, module, case):
    # Preserve relative paths to the shared cycle ruleset and the standard k8s extractor.
    repo = ROOT.parents[2]
    example = ROOT / lane
    project = Path(temp) / example.relative_to(repo)
    for folder in (example / "siv", *packages(example)):
        shutil.copytree(folder, Path(temp) / folder.relative_to(repo),
                        ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    env = os.environ.copy()
    if hasattr(module, "prepare"):
        module.prepare(case, project, env)
    return project, env


def cli(project, env):
    def siv(*args, code=0):
        result = subprocess.run(
            ["siv", *args, "--format", "json"], cwd=project, env=env,
            stdout=subprocess.PIPE, text=True,
        )
        if result.returncode != code:
            raise AssertionError(f"{args} exited {result.returncode}, expected {code}\n{result.stdout}")
        return json.loads(result.stdout)

    return siv


def certify(project, env):
    siv = cli(project, env)
    if siv("check", "--strict")["rules_checked"] != 1:
        raise AssertionError("Expected exactly one active policy")
    for package in packages(project):
        if not siv("certify", str(package))["certified"]:
            raise AssertionError(f"Could not certify {package}")

    if (project / "siv/integration").is_dir():
        siv("test", "--integration")
    return siv


def check_verdict(report, label, rule_name, files, subjects, expected, *, source_file=None):
    rule, = report["verdicts"]
    runtime, = report["profile"]["extractors"]
    # Kubernetes uses canonical IDs. Other examples prefix IDs with the input path.
    hits = sorted((f["entity_id"], f["source_file"], f["line"]) for f in rule["findings"])
    locations = sorted((key, source_file or key.split("#")[0].split(":")[0], line)
                       for key, line in expected)
    count = rule["entities_evaluated"]
    if (report["l1"]["status"] != "pass" or rule["rule"] != rule_name
            or rule["status"] != ("FAIL" if expected else "PASS")
            or runtime["files"] != files or not count
            or count != subjects
            or hits != locations):
        raise AssertionError(
            f"{label}: {rule['rule']} {rule['status']}, files={runtime['files']}, "
            f"subjects={count}, findings={hits}, expected {expected}"
        )
    return runtime["scopes_extracted"]


def outcome(report):
    rule, = report["verdicts"]
    extractor, = report["profile"]["extractors"]
    return (rule["status"], rule["entities_evaluated"], rule["findings"],
            extractor["entities"], extractor["relations"])


def full_scopes(project, files):
    extractor, _ = packages(project)
    manifest = tomllib.loads((extractor / "siv.extractor.toml").read_text(encoding="utf-8"))
    return files if manifest["extractor"]["cache_scope"] == "per_file" else 1


def exercise(project, original, hashes, module, case, env, bypass_first):
    source = project / "source"
    siv = certify(project, env)
    full = full_scopes(project, case["files"])
    required = {"cold": full, "warm": 0, "edit": 1, "uncached_edit": full, "restored": 1}
    times = {}
    scopes = {}

    def check(label, expected, subjects, *extra):
        start = time.perf_counter()
        report = siv("run", "--profile", *extra, code=1 if expected else 0)
        times[label] = round((time.perf_counter() - start) * 1000, 2)
        scopes[label] = check_verdict(report, label, module.RULE, case["files"], subjects, expected)
        if scopes[label] != required[label]:
            raise AssertionError(f"Unexpected extraction for {label}: {scopes}")
        return report

    before = case.get("findings", [])
    cold = check("cold", before, case["subjects"])
    warm = check("warm", before, case["subjects"])
    hit = module.mutate(case, source)
    edited = inventory(source)
    changed = [p for p in hashes if hashes[p] != edited.get(p)]
    if set(hashes) != set(edited) or len(changed) != 1:
        raise AssertionError(f"Expected one modified input, got {changed}")
    additional = case.get("additional_hits", [])
    after = [*before, hit, *additional]
    # The bypass must leave the original cache untouched in either order.
    if bypass_first:
        fresh = check("uncached_edit", after, case["edited_subjects"], "--no-cache")
    edit = check("edit", after, case["edited_subjects"])
    if not bypass_first:
        fresh = check("uncached_edit", after, case["edited_subjects"], "--no-cache")
    shutil.rmtree(source)
    shutil.copytree(original, source)
    restored = check("restored", before, case["subjects"])
    if not (outcome(cold) == outcome(warm) == outcome(restored) and outcome(edit) == outcome(fresh)):
        raise AssertionError("The cache changed the result")
    planted, = [f for f in edit["verdicts"][0]["findings"]
                if (f["entity_id"], f["line"]) == hit]
    return {
        "siv": cold["build"]["revision"], "rule": module.RULE,
        "subjects": case["subjects"], "findings": before,
        "edited_subjects": edit["verdicts"][0]["entities_evaluated"],
        "changed_file": changed[0], "additional_hits": additional,
        "regression": {k: planted[k] for k in ("entity_id", "source_file", "line")},
        "scopes_extracted": scopes, "wall_ms": times,
    }


def load(lane):
    return SimpleNamespace(**runpy.run_path(str(ROOT / lane / "case.py")))


def run(lane, module, repo, archive, *, bypass_first=False):
    case = module.PROJECTS[repo] if repo else module.FIXTURE
    with tempfile.TemporaryDirectory() as temp:
        project, env = prepare(temp, lane, module, case)
        original = Path(temp) / "original"
        summary = {"lane": lane, "repo": repo, "rev": case.get("rev")}
        if repo:
            summary.update(fetch(repo, case, lambda p: module.include(case, p), original, archive))
        else:
            shutil.copytree(ROOT / lane / "fixture", original,
                            ignore=shutil.ignore_patterns(".siv", "__pycache__", "*.pyc", ".DS_Store"))
        hashes = inventory(original)
        summary.update(inputs(original, hashes))
        if repo:
            check_snapshot(summary)
        if summary["files"] != case["files"]:
            raise AssertionError(f"Selected {summary['files']} files, expected {case['files']}")
        shutil.copytree(original, project / "source")
        summary.update(exercise(project, original, hashes, module, case, env, bypass_first))
        return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lane", choices=LANES, nargs="?", help="default: all languages")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--repo", help="owner/repository from the pinned list")
    mode.add_argument("--all", action="store_true", help="download every selected snapshot")
    parser.add_argument("--archive", type=Path, help="local GitHub tar.gz for --repo")
    parser.add_argument("--bypass-first", action="store_true",
                        help="measure the edited input without the cache before the ordinary run")
    parser.add_argument("--json", action="store_true", help="emit one JSON object per run")
    args = parser.parse_args()
    if args.archive and not args.repo:
        parser.error("--archive requires --repo")
    found = False
    for lane in ([args.lane] if args.lane else LANES):
        module = load(lane)
        for name in (module.PROJECTS if args.all or args.repo else [None]):
            if args.repo and args.repo != name:
                continue
            found = True
            result = run(lane, module, name, args.archive, bypass_first=args.bypass_first)
            if args.json:
                print(json.dumps(result), flush=True)
            else:
                print(f"{name or lane + ' fixture'} · {result['rule']} · files {result['files']:,} · "
                      f"subjects {result['subjects']:,} · existing findings {len(result['findings'])}")
                for entity, line in result["findings"]:
                    print(f"  observed {entity}, line {line}")
                hit = result["regression"]
                print(f"  edited {result['changed_file']}")
                print(f"  new finding at {hit['source_file']}:{hit['line']} · {hit['entity_id']}")
                for entity, line in result["additional_hits"]:
                    print(f"  also {entity}, line {line}")
                timing = " · ".join(f"{name} {ms:.1f}" for name, ms in result["wall_ms"].items())
                print(f"  restored original result · wall ms · {timing}", flush=True)
    if not found:
        parser.error("No matching pinned repository")


if __name__ == "__main__":
    main()
