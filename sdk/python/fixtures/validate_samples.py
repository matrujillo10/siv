"""Acceptance checks for this particular synthetic corpus, not general SDK policy."""
import hashlib
import json
import os
from pathlib import Path
import stat

from fixtures.project_ruff import encode, project, unique_object
from siv_astgrep import parse_astgrep_json
from siv_sarif import parse_sarif, parse_semgrep_json

CANONICAL = Path("/tmp/siv-fixture-sample")
# Relative source, SDK line, half-open character span, number of ranges including children.
QUERIES = {
    "astgrep-run-python.stream.jsonl": ("app/api.py", 5, 25, 57, 2),
    "astgrep-run-python-multiarg.compact.json": ("app/api.py", 12, 11, 70, 8),
    "astgrep-run-python-metavars.pretty.json": ("app/api.py", 11, 14, 48, 3),
    "astgrep-run-typescript.stream.jsonl": ("web/client.ts", 2, 14, 70, 3),
    "astgrep-scan-rule.stream.jsonl": ("app/api.py", 11, 14, 48, 4),
}
EMPTY = {"astgrep-run-nomatch.stream.jsonl", "astgrep-run-nomatch.compact.json"}
OUTPUTS = set(QUERIES) | EMPTY | {"ruff.sarif", "semgrep.json", "semgrep.sarif"}
SOURCES = {
    "app/api.py": "1cbd42a0a33ac05c81a909346c1858bb8dd46b2b0bf6b49cb8926e6ca1af9740",
    "app/users.py": "d1210dc6e783bd8a732811cdc37acc335e5f91abe7835eb49bc4f3895e46c177",
    "rules/fetch-without-timeout.yml": "49e38f6017967e900054c74a6c21789a9e131c3227cf28bd0d706acc165a060b",
    "rules/pii-taint.yml": "546854f10e7a54de72e55c989ce7a31626c846c58f11d637b3b28dedc300c390",
    "web/client.ts": "caefdea23932de323d1bcc5b75a6a645bc2238984a7e6cba7bc22e157b3686a0",
}
# SHA-256 of normalized JSON. Retain field coverage beyond the SDK projection.
DOCUMENTS = {
    "astgrep-run-python-metavars.pretty.json": "8e89d69ebcce0d32183c89e290ddca94225542e076f1bed67a22284008131296",
    "astgrep-run-python-multiarg.compact.json": "4287b16f90bf4d528b8ceedbd56739e5a0482230bb424a4a325bc90b88284532",
    "astgrep-run-python.stream.jsonl": "32a180b92c14b4cc542b4c5bf118d146d54b03e73b40fe0d7cde82b905e39c33",
    "astgrep-run-typescript.stream.jsonl": "da77d12f06174459d242f597b37fc1319c32ed59d4b5c2d1f861a1a47dbcb010",
    "astgrep-scan-rule.stream.jsonl": "48ac95ea889e8bdddcd141481e555e6dd5a856908305161a33d09bd2e2292d6b",
    "semgrep.json": "6b2eb4cf421b8b9871bca654790354a092d777db2d8bef678166856dec413bcc",
    "semgrep.sarif": "be4f1e7ac40a5317bca4ed77fb19097a1b4e15e45fbf4f0ca82f8d0619ee87a9",
}


def require(ok, label):
    if not ok:
        raise ValueError(f"Synthetic fixture mismatch: {label}")


def invalid_constant(value):
    raise ValueError(f"Invalid JSON constant {value}")


def decode(raw):
    return json.loads(raw, object_pairs_hook=unique_object, parse_constant=invalid_constant)


def pinned(name, doc):
    data = json.dumps(doc, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    require(hashlib.sha256(data).hexdigest() == DOCUMENTS[name], name)


def regular(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, path)


def sources(root, *, temporary=False):
    require(stat.S_ISDIR(root.lstat().st_mode), root)
    # Only these three source directories and the harness output are expected.
    dirs = {Path(name).parent.name for name in SOURCES}
    require({p.name for p in root.iterdir()} == dirs | ({"output"} if temporary else set()), root)
    for directory in dirs:
        parent = root / directory
        require(stat.S_ISDIR(parent.lstat().st_mode), parent)
        expected = {root / name for name in SOURCES if Path(name).parent.name == directory}
        require(set(parent.iterdir()) == expected, parent)
    result = {}
    for name, digest in SOURCES.items():
        path = root / name
        regular(path)
        data = path.read_bytes()
        require(hashlib.sha256(data).hexdigest() == digest, path)
        result[name] = data
    return result


def ranges(node):
    if isinstance(node, list):
        for child in node:
            yield from ranges(child)
    elif isinstance(node, dict):
        if "range" in node:
            yield node
        for child in node.values():
            yield from ranges(child)


def interval(data, line, left, right):
    rows = data.splitlines(keepends=True)
    require(all(type(x) is int for x in (line, left, right)) and 1 <= line <= len(rows), "line")
    row = rows[line - 1].decode("utf-8").rstrip("\r\n")
    require(0 <= left < right <= len(row), "columns")
    base = sum(map(len, rows[:line - 1]))
    cols = tuple(len(row[:i].encode()) for i in (left, right))
    return row, cols, tuple(base + i for i in cols)


def check_match(name, raw, sample, run, data):
    path, line, left, right, count = QUERIES[name]
    doc = decode(raw)
    if name.endswith(".jsonl"):
        item = doc
    else:
        require(isinstance(doc, list) and len(doc) == 1, name)
        item = doc[0]
    require(isinstance(item, dict), name)
    file = item["file"]
    require(isinstance(file, str) and not os.path.isabs(file), name)
    # Do not normalize away a trailing separator or an invalid parent before stat.
    for root in (sample, run):
        require(os.path.samefile(os.path.join(root, file), root / path), file)
    # Check the wire points before the adapter can coerce or index them.
    for edge, column in (("start", left), ("end", right)):
        point = item["range"][edge]
        require(type(point["line"]) is int and type(point["column"]) is int, name)
        require((point["line"], point["column"]) == (line - 1, column), name)
    match, = parse_astgrep_json(raw, project_root=CANONICAL, base_dir=CANONICAL)
    require((match.file, match.line, match.end_line, match.col, match.end_col)
            == (path, line, line, left, right), name)
    row, columns, _ = interval(data, line, left, right)
    require(item["lines"] in (row, row + "\n", row + "\r\n"), name)
    require((match.col_utf8, match.end_col_utf8) == columns, name)
    nodes = list(ranges(item))
    require(len(nodes) == count, name)
    for node in nodes:
        span = node["range"]
        start, end = span["start"], span["end"]
        a, b = start["column"], end["column"]
        require(all(type(v) is int and v == line - 1 for v in (start["line"], end["line"])), name)
        require(type(a) is int and type(b) is int and left <= a < b <= right, name)
        _, _, (lo, hi) = interval(data, line, a, b)
        offsets = span["byteOffset"]
        require(all(type(offsets[k]) is int for k in ("start", "end")), name)
        require(offsets == {"start": lo, "end": hi} and data[lo:hi].decode() == node["text"], name)
    item.update(file=path, lines=row)
    pinned(name, doc)


def region(result, path, data, text):
    location, = result["locations"]
    physical = location["physicalLocation"]
    require(physical["artifactLocation"]["uri"] == path, path)
    span = physical["region"]
    line = span["startLine"]
    require(line == span["endLine"], path)
    a, b = span["startColumn"], span["endColumn"]
    row, _, offsets = interval(data, line, a - 1, b - 1)
    require(row[a - 1:b - 1] == text, path)
    return (line, a, offsets[0]), (line, b, offsets[1])


def diagnostics(folder, data):
    ruff = folder / "ruff.sarif"
    clean = project(decode(ruff.read_text(encoding="utf-8")), CANONICAL)
    require(encode(clean) == ruff.read_bytes(), ruff)
    for result, text in zip(clean["runs"][0]["results"], ("cmath", ";", "estimate"), strict=True):
        region(result, (CANONICAL / "app/api.py").as_uri(), data["app/api.py"], text)

    native, report = (decode((folder / name).read_text(encoding="utf-8"))
                      for name in ("semgrep.json", "semgrep.sarif"))
    found, = native["results"]
    run, = report["runs"]
    result, = run["results"]
    path = "app/users.py"
    points = region(result, path, data[path], "board.paint(caption)")
    require(found["path"] == path and points == ((4, 5, 109), (4, 25, 129)), path)
    for key, (line, col, offset) in zip(("start", "end"), points):
        require(found[key] == dict(line=line, col=col, offset=offset), key)
    a, = parse_semgrep_json(native)
    b, = parse_sarif(report)
    for finding in (a, b):
        require((finding.rule_id, finding.file, finding.line, finding.col, finding.level)
                == ("rules.badge-on-board", path, 4, 5, "error"), path)
        require(finding.message == found["extra"]["message"] and not finding.code_flow, path)
    pinned("semgrep.json", native)
    pinned("semgrep.sarif", report)


def validate(folder, sample, run):
    data = sources(sample)
    if run != sample:
        require(sources(run, temporary=True) == data, "temporary sources")
    for name in OUTPUTS:
        regular(folder / name)
    for name, (path, *_) in QUERIES.items():
        check_match(name, (folder / name).read_text(encoding="utf-8"), sample, run, data[path])
    diagnostics(folder, data)
