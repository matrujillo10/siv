"""Measure a local branch-count convention without importing the project."""
import ast
import json
from pathlib import Path
import sys


def branches(node):
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
        return 0
    count = int(isinstance(node, (ast.If, ast.IfExp, ast.For, ast.AsyncFor,
                                   ast.While, ast.ExceptHandler)))
    if isinstance(node, ast.BoolOp):
        count = len(node.values) - 1
    return count + sum(branches(child) for child in ast.iter_child_nodes(node))


def functions(side):
    seen = set()
    for file in sorted(side["files"]):
        relative = Path(file).relative_to(side["path"]).as_posix()
        for node in ast.parse(Path(file).read_bytes(), relative).body:
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            key = f"{relative}:{node.name}"
            if key in seen:
                raise ValueError(f"duplicate top-level definition {key}")
            seen.add(key)
            score = 1 + sum(branches(statement) for statement in node.body)
            fact = {"kind": "entity", "type": "Python.Function", "id": key,
                    "attrs": {"complexity": score}, "source_file": file, "line": node.lineno}
            yield key, fact, ast.dump(node)


def compare(target):
    old = {}
    for key, fact, tree in functions(target["previous"]):
        old[key] = tree
        yield {"snapshot": "previous", "fact": fact}
    for key, fact, tree in functions(target):
        row = {"snapshot": "current", "fact": fact}
        if key in old:
            row["pair"] = {"previous_id": key, "modified": old[key] != tree}
        yield row


if __name__ == "__main__":
    target, = json.load(sys.stdin)["targets"]
    for row in compare(target):
        print(json.dumps(row))
