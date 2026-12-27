"""Extract Python syntax without importing the application or opening a database."""
import ast
import json
import sys
from pathlib import Path

QUERY_METHODS = {"execute", "executemany", "executescript", "query", "fetch", "fetchrow", "fetchval"}
HTTP = {"requests", "httpx", "aiohttp"}


def classify(parts):
    if parts[0] in HTTP:
        return "", "http"
    if parts[0] != "app" or len(parts) < 2:
        return None
    feature = parts[1]
    if feature in {"main", "clients", "common"}:
        return feature, feature
    layer = parts[2] if len(parts) > 2 else "unknown"
    if parts[2:4] == ["db", "tables"]:
        layer = "tables"
    return feature, layer


def dependencies(node):
    if isinstance(node, ast.Import):
        for alias in node.names:
            yield alias.name.split(".")
    elif isinstance(node, ast.ImportFrom):
        if node.level:
            raise ValueError(f"Use absolute imports in this example (line {node.lineno})")
        for alias in node.names:
            yield [*node.module.split("."), alias.name]


def facts(path, root):
    rel = path.relative_to(root)
    feature, layer = classify(rel.with_suffix("").parts)
    # Table declarations belong to the db package on the importing side.
    if layer == "tables":
        layer = "db"
    tree = ast.parse(path.read_bytes(), filename=str(rel))
    occurrences = {}

    def emit(kind, node, name, **attrs):
        key = f"{rel}:{kind}:{name}"
        occurrences[key] = occurrences.get(key, 0) + 1
        print(json.dumps(dict(kind="entity", type=f"py.{kind}", id=f"{key}:{occurrences[key]}",
                              source_file=str(rel), line=node.lineno, attrs=dict(layer=layer, **attrs))))

    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            if node.func.attr in QUERY_METHODS:
                emit("Query", node, node.func.attr, method=node.func.attr)
        for parts in dependencies(node):
            destination = classify(parts)
            if destination:
                owner, target = destination
                emit("Dependency", node, ".".join(parts), target=target, same_module=owner == feature)


if __name__ == "__main__":
    request = json.load(sys.stdin)
    root = Path(request["project_root"])
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for target in request["targets"]:
        for filename in sorted(target["files"]):
            facts(Path(filename), root)
