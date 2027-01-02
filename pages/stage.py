"""Seal the docs-only build, pin its 215 repository links and verify the upload tree."""
import re
import stat
import subprocess
import sys
from hashlib import sha256
from pathlib import Path

SEAL = "be2c2f75c732fc42ec38e0b81bec9371ba3b604c791a62c76066ed244d70b673"
LINK = re.compile(rb'href="https://github[.]com/matrujillo10/siv/(blob|tree)/main/([A-Za-z0-9_./-]+)"')
OUTPUT = Path("pages-docs-output")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def directory(path):
    require(stat.S_ISDIR(path.lstat().st_mode), f"expected directory: {path}")


def regular(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, f"expected single file: {path}")
    require(stat.S_IMODE(info.st_mode) == 0o644, f"unexpected mode: {path}")
    return path.read_bytes()


def inventory():
    directory(Path("pages"))
    raw = regular(Path("pages/inventory.tsv"))
    require(sha256(raw).hexdigest() == SEAL, "unreviewed inventory")
    header, *lines = raw.decode("ascii").splitlines()
    require(header == "path\tbytes\tmode\tsha256" and len(lines) == 44, "inventory format")
    result = {}
    for line in lines:
        name, size, mode, digest = line.split("\t")
        require(name not in result and mode == "0644", "duplicate path or wrong mode")
        require(re.fullmatch(r"[a-z0-9_-]+(?:/[a-z0-9_-]+)*\.[a-z]+", name)
                and name.split("/")[0] in ("index.html", "assets", "docs", "examples"), name)
        result[name] = int(size), digest
    return result


def snapshot(root, names):
    # Compare directory entries as spelled, including hidden and empty directories.
    children = {}
    for name in names:
        path = Path(name)
        for parent in path.parents:
            children.setdefault(parent, set()).add(path.name)
            path = parent
    for folder in sorted(children, key=lambda p: len(p.parts)):
        directory(root / folder)
        require({f.name for f in (root / folder).iterdir()} == children[folder], f"scope: {folder}")
    return {name: regular(root / name) for name in names}


def pin(data, sha, paths):
    require(re.fullmatch("[0-9a-f]{40}", sha), "expected full commit ID")
    seen = []

    def replace(match):
        kind, path = (v.decode("ascii") for v in match.groups())
        require(paths.get(path) == kind, f"missing or wrong Git target: {path}")
        seen.append((kind, path))
        return match[0].replace(b"/main/", b"/" + sha.encode("ascii") + b"/", 1)

    result = {name: LINK.sub(replace, raw) if name.endswith(".html") else raw for name, raw in data.items()}
    require(len(seen) == 215 and len(set(seen)) == 151
            and sum(kind == "tree" for kind, _ in seen) == 21, "repository link count")
    return result


def tracked(tree):
    raw = subprocess.check_output(["git", "ls-tree", "-rz", "-t", tree])
    paths = {}
    for line in raw.split(b"\0"):
        if line:
            meta, path = line.split(b"\t", 1)
            mode, kind, _ = meta.split()
            if mode in (b"100644", b"100755", b"040000"):
                paths[path.decode("utf-8")] = kind.decode("ascii")
    return paths


def package(operation, sha, paths):
    require(operation in ("stage", "verify"), "unknown operation")
    manifest = inventory()
    directory(Path("site"))
    data = snapshot(Path("site/dist"), manifest)
    for name, raw in data.items():
        require((len(raw), sha256(raw).hexdigest()) == manifest[name], f"content: {name}")
    expected = pin(data, sha, paths)
    if operation == "stage":
        OUTPUT.mkdir()
        for name, raw in expected.items():
            target = OUTPUT / name
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as stream:
                stream.write(raw)
    require(snapshot(OUTPUT, expected) == expected, "packaged bytes differ")
    print(operation, len(expected), sum(map(len, expected.values())), sha, SEAL)


if __name__ == "__main__":
    operation, sha = sys.argv[1:]
    head = subprocess.check_output(["git", "rev-parse", "--verify", "HEAD"]).decode().strip()
    require(head == sha and re.fullmatch("[0-9a-f]{40}", sha), "wrong checkout")
    package(operation, sha, tracked(sha))
