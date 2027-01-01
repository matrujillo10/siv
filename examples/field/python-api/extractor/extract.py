"""Report declared module functions. Never import the analyzed project."""
import ast
import json
from pathlib import Path
import sys


def functions(side):
    seen = set()
    for file in sorted(side["files"]):
        path = Path(file)
        module = path.relative_to(side["path"])
        if any(part.startswith("_") for part in module.parts):
            continue
        for node in ast.parse(path.read_bytes(), str(module)).body:
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            if node.name.startswith("_"):
                continue
            if any(ast.unparse(d).split(".")[-1] == "overload" for d in node.decorator_list):
                continue
            key = f"{module.as_posix()}:{node.name}"
            if key in seen:
                raise ValueError(f"ambiguous top-level function: {key}")
            seen.add(key)
            args = node.args
            positional = len(args.posonlyargs) + len(args.args) - len(args.defaults)
            attrs = {"required": positional + args.kw_defaults.count(None)}
            if node.returns is not None:
                attrs["return_hint"] = ast.unparse(node.returns)
            fact = {
                "kind": "entity", "type": "Python.Function", "id": key,
                "attrs": attrs, "source_file": file, "line": node.lineno,
            }
            signature = (type(node).__name__, ast.dump(args), attrs.get("return_hint"))
            yield key, fact, signature


def compare(target):
    previous = {}
    for key, fact, signature in functions(target["previous"]):
        previous[key] = signature
        yield {"snapshot": "previous", "fact": fact}
    for key, fact, signature in functions(target):
        row = {"snapshot": "current", "fact": fact}
        if key in previous:
            row["pair"] = {"previous_id": key, "modified": previous[key] != signature}
        yield row


if __name__ == "__main__":
    target, = json.load(sys.stdin)["targets"]
    for result in compare(target):
        print(json.dumps(result))
