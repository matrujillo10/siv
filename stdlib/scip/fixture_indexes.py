"""Reproduce the pinned SCIP fixtures. Run in a private checkout with stable sources."""
from contextlib import ExitStack
from hashlib import sha256
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory

# Installed SHA-256 first, then any accepted Python captures with external documentation.
INDEXES = {
    "orderdesk/index.scip": (
        "18681d0f3097ef49f5fa4ce2bf71d5df81ab5d9eb32003ebc6c2acab57f5c0f3",
        "df39c837c319a9b016d8176cb0b529d4472bcf5131651b052c0ba5105f3dc58f",
        "e0b02f59ad76b6ad93feac57a154d1266d04ffe0228c14600ffe312277b91efc",
    ),
    "large/input/billing-py/index.scip": (
        "1b0d39788dd08a4810f22bd481447ad9335e907ac1308dd06158e2664d4caa11",
        "993af139420e19d984cfd48659a652078b77f305511c521c1696865d4a0c4136",
        "6a73c6250389cd3652e3c7acf0c4aab911fa7abd0f8c967190b611334bb11308",
    ),
    "large/input/gateway-ts/index.scip": (
        "3a09b50c4ccc93e4e59b556c2dd12f74542657d6bd926ae82ce43ef7af2130db",
    ),
    "large/input/ledger-go/index.scip": (
        "0101d20b5c0a77d6d2727a112d0745c5aea05cb591da0a586bff09de060b7a50",
    ),
    "medium/input/index.scip": (
        "4854df2110b329868bcf7f07625b52bb3a94c9b69c3d18acb2c892a2dffff129",
    ),
    "small/input/index.scip": (
        "937349358e0ae432e5075c5ec0c250f6d3744e1d092958fa698d703c2a5e9b28",
        "40d1a8cebd858c8e760cfae1889f47d2e4043de07006a3b662ea5aaba8ef36d8",
        "0056113bd56b1d2c360627afe5d9503be17e2fca9e500d369046f5ae7f8f1ed7",
    ),
}
FACTS = {
    "large/expected.facts.jsonl": "54724288f4b4170090c0e4d7239c6cafa11833fc66cebd9572b1850d33430114",
    "medium/expected.facts.jsonl": "1ee7516d7f172c38b27135f9c5dd94cd9faac4378beca174b83007429062813a",
    "small/expected.facts.jsonl": "b74eae3d22403bc897d9cff0e09b316637d0afd11fa2d9022fdf80155ad2482d",
}
SOURCES = {
    "example": "295a2e259e47b6520679d28458b351aafa8008fe4d99d8ff6e3aebd460fcdc60",
    "l2": "9c24205a3cfa3baa49719378c0741b14bbb4b88b823b71f87235d3a1487b9a20",
}


def require(ok, path):
    if not ok:
        raise ValueError(f"Unreviewed SCIP fixture: {path}")


def fields(data):
    # The two layers in these pinned captures contain only length-delimited fields.
    i = 0
    while i < len(data):
        start = i
        tag = data[i]
        i += 1
        require(tag in (10, 18, 26), "field")
        size = 0
        for shift in range(0, 35, 7):
            require(i < len(data), "length")
            value = data[i]
            i += 1
            size |= (value & 127) << shift
            if value < 128:
                break
        else:
            raise ValueError("Bad SCIP length")
        end = i + size
        require(end <= len(data), "truncation")
        yield tag >> 3, data[i:end], data[start:end]
        i = end


def reviewed(key, data):
    pins = INDEXES[key]
    require(sha256(data).hexdigest() in pins, key)
    if len(pins) == 1:
        return data
    result = bytearray()
    for number, value, raw in fields(data):
        if number != 3:
            result.extend(raw)
            continue
        # Preserve the symbol field verbatim. Discard only repeated documentation.
        symbol, *docs = fields(value)
        require(symbol[0] == 1 and all(n == 3 for n, _, _ in docs), key)
        require(len(symbol[2]) < 128, key)
        result.extend(bytes((26, len(symbol[2]))) + symbol[2])
    require(sha256(result).hexdigest() == pins[0], key)
    return bytes(result)


def inventory(root, group, outputs):
    require(root.is_dir() and not root.is_symlink(), root)
    sources = sha256()
    seen = set()
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            continue
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, path)
        key = path.relative_to(root).as_posix()
        if key in outputs:
            seen.add(key)
        else:
            digest = sha256(path.read_bytes()).hexdigest()
            sources.update(key.encode() + b"\0" + digest.encode() + b"\n")
    require(sources.hexdigest() == SOURCES[group], root)
    return seen


def extract(exe, root, paths):
    payload = {"project_root": str(root), "cache_scope": "per_target", "options": {},
               "targets": [{"scope_key": ".", "path": str(root), "files": sorted(map(str, paths))}]}
    return subprocess.run([exe], input=json.dumps(payload).encode(), check=True,
                          stdout=subprocess.PIPE).stdout


def prepare(group, work, dest, exe=None):
    keys = {k for k in INDEXES if k.startswith("orderdesk/") == (group == "example")}
    facts = FACTS if group == "l2" else {}
    outputs = keys.union(facts)
    inventory(dest, group, outputs)
    require(inventory(work, group, keys) == keys, work)
    ready = {}
    for key in sorted(keys):
        path = work / key
        ready[key] = reviewed(key, path.read_bytes())
        path.write_bytes(ready[key])
    for key, expected in facts.items():
        root = (work / key).parent / "input"
        paths = [work / k for k in keys if (work / k).is_relative_to(root)]
        ready[key] = extract(exe, root, paths)
        require(sha256(ready[key]).hexdigest() == expected, key)
    require(inventory(work, group, keys) == keys, work)
    for key in keys:
        require((work / key).read_bytes() == ready[key], key)
    inventory(dest, group, outputs)
    return ready


def stage(path, data, mode):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode), "wb") as out:
        out.write(data)
    require(stat.S_IMODE(path.stat().st_mode) == mode and path.read_bytes() == data, path)


def install(dest, ready):
    # Stage every byte before publishing anything. An interruption can leave a prefix.
    with ExitStack() as stack:
        pending = []
        for key, data in sorted(ready.items()):
            path = dest / key
            previous = path.read_bytes() if path.exists() else None
            if previous == data:
                continue
            mode = stat.S_IMODE(path.stat().st_mode) if previous is not None else 0o644
            require(mode in (0o600, 0o644), path)
            temp = Path(stack.enter_context(TemporaryDirectory(dir=path.parent)))
            stage(temp / "new", data, mode)
            if previous is not None:
                stage(temp / "old", previous, mode)
            pending.append((temp, path))
        changed = []
        try:
            for temp, path in pending:
                os.replace(temp / "new", path)
                changed.append((temp, path))
        except OSError:
            for temp, path in reversed(changed):
                if (temp / "old").exists():
                    os.replace(temp / "old", path)
                else:
                    path.unlink()
            raise


if __name__ == "__main__":
    group, work, dest, *args = sys.argv[1:]
    require(group in SOURCES and len(args) == int(group == "l2"), group)
    target = Path(dest).absolute()
    scratch = Path(work).absolute()
    require(not target.is_symlink() and not scratch.is_symlink(), group)
    require(not target.resolve().is_relative_to(scratch.resolve())
            and not scratch.resolve().is_relative_to(target.resolve()), group)
    install(target, prepare(group, scratch, target, *args))
