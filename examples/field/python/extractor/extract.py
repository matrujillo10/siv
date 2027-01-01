"""Read source as data. No project imports or third-party packages."""
import ast
import json
import sys
from pathlib import Path


def extract(path, root):
    relative = path.relative_to(root).as_posix()
    for cls in ast.parse(path.read_bytes(), filename=relative).body:
        if not isinstance(cls, ast.ClassDef):
            continue
        call = next(
            (node for node in reversed(cls.body)
             if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
             and node.name == "__call__"),
            None,
        )
        args = call.args if call else None
        positional = args.posonlyargs + args.args if args else []
        yield {
            "kind": "entity",
            "type": "py.Class",
            "id": f"{relative}:{cls.name}",
            "source_file": relative,
            "line": (call or cls).lineno,
            "attrs": {
                "middleware_name": cls.name.endswith("Middleware") and cls.name != "Middleware",
                "async_call": isinstance(call, ast.AsyncFunctionDef),
                "positional": ",".join(arg.arg for arg in positional),
                "required_keywords": args.kw_defaults.count(None) if args else 0,
            },
        }


if __name__ == "__main__":
    request = json.load(sys.stdin)
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for target in request["targets"]:
        for filename in sorted(target["files"]):
            for fact in extract(Path(filename), Path(request["project_root"])):
                print(json.dumps(fact))
