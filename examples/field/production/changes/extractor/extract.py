"""Compare selected files as data. Never import the application."""
import ast
import json
from pathlib import Path
import sys


def module(text, path):
    tree = ast.parse(text, path, type_comments=True)
    lines = text.split("\n")
    ignores = sum(not lines[t.lineno - 1].lstrip().startswith("#") for t in tree.type_ignores)
    headers = {}
    for fn in tree.body:
        if not isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)) or fn.name.startswith("_"):
            continue
        if fn.name in headers:
            raise ValueError(f"duplicate public function {fn.name} on line {fn.lineno}")
        # Retain parameters, type parameters, annotations and async status.
        fn.body, fn.decorator_list, fn.type_comment = [ast.Pass()], [], None
        headers[fn.name] = ast.unparse(fn).removesuffix(":\n    pass")
    return {"signatures": "\n".join(sorted(headers.values())), "ignores": ignores}


def observe(side):
    for file in sorted(side["files"]):
        path = Path(file)
        relative = path.relative_to(side["path"])
        key = relative.as_posix()
        try:
            text = path.read_text(encoding="utf-8-sig")
            if path.name == "api.py":
                kind = "Files.Module"
                attrs = version = module(text, key)
            else:
                kind = "Files.Markdown"
                version = " ".join(text.split())
                attrs = {"nonblank": bool(version)}
        except (OSError, SyntaxError, ValueError, RecursionError) as exc:
            sys.exit(f"error: {key}:{getattr(exc, 'lineno', 1)}: {exc}")
        fact = {"kind": "entity", "type": kind, "id": key, "source_file": file, "line": 1,
                "attrs": {"feature": relative.parent.as_posix(), **attrs}}
        yield key, fact, version


def compare(request):
    if request["options"]:
        sys.exit("error: feature-files takes no options")
    target, = request["targets"]
    previous = {}
    rows = []
    for key, fact, version in observe(target["previous"]):
        previous[key] = version
        rows.append({"snapshot": "previous", "fact": fact})
    for key, fact, version in observe(target):
        row = {"snapshot": "current", "fact": fact}
        if key in previous:
            row["pair"] = {"previous_id": key, "modified": previous[key] != version}
        rows.append(row)
    return rows


if __name__ == "__main__":
    for row in compare(json.load(sys.stdin)):
        print(json.dumps(row))
