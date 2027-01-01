"""Emit direct Python definitions and their previous namesakes, without imports."""
import ast
import json
import sys
from pathlib import Path


def definitions(module, path):
    for scope in [module, *(s for s in module.body if isinstance(s, ast.ClassDef))]:
        prefix = "" if scope is module else scope.name + "."
        previous = {}
        for node in scope.body:
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            key = f"{path}:{prefix}{node.name}:{node.lineno}"
            at = {"source_file": path, "line": node.lineno}
            yield {
                "kind": "entity", "type": "py.Function", "id": key,
                "attrs": {"name": node.name}, **at,
            }
            if node.name in previous:
                yield {
                    "kind": "relation", "name": "py.Function.redefines",
                    "from": key, "to": previous[node.name], **at,
                }
            previous[node.name] = key


def main(request):
    if request["options"]:
        sys.exit("error: this extractor takes no options")
    output = ['{"kind":"header","schema_version":1}']
    files = (p for target in request["targets"] for p in target["files"])
    for filename in sorted(files):
        path = Path(filename)
        relative = path.relative_to(request["project_root"]).as_posix()
        try:
            tree = ast.parse(path.read_bytes(), filename=relative)
        except (OSError, SyntaxError, ValueError, RecursionError) as exc:
            sys.exit(f"error: {relative}:{getattr(exc, 'lineno', 1)}: {exc}")
        output.extend(json.dumps(f) for f in definitions(tree, relative))
    print("\n".join(output))


if __name__ == "__main__":
    main(json.load(sys.stdin))
