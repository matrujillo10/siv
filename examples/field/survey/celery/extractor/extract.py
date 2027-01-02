"""Observe explicit imports and task definitions, without importing the application."""
import ast
import json
from pathlib import Path
import sys


def package(target, root):
    # Each target is one Python package. Resolve imports only among the selected files.
    base = Path(target["path"])
    files = {Path(p): Path(p).relative_to(root).as_posix() for p in sorted(target["files"])}
    entry = base / "__init__.py"
    if entry not in files:
        sys.exit(f"error: {entry.relative_to(root)}:1: missing package initializer")

    for path, source in files.items():
        yield {"kind": "entity", "type": "jobs.Module", "id": source,
               "attrs": {"entry": path == entry}, "source_file": source, "line": 1}
        try:
            tree = ast.parse(path.read_bytes(), filename=source)
        except (OSError, SyntaxError, ValueError, RecursionError) as exc:
            sys.exit(f"error: {source}:{getattr(exc, 'lineno', 1)}: {exc}")
        decorators, seen = set(), set()
        for node in tree.body:
            if isinstance(node, ast.ImportFrom):
                if not node.level and node.module == "celery":
                    decorators.update(a.asname or a.name for a in node.names if a.name == "shared_task")
                if not node.level or not node.module:
                    continue
                # "from .jobs import tick" names jobs. "from . import tick" can name an attribute.
                if node.level > len(path.relative_to(base).parts):
                    sys.exit(f"error: {source}:{node.lineno}: relative import leaves the selected package")
                module = path.parents[node.level - 1].joinpath(*node.module.split("."))
                matches = [p for p in (module.with_suffix(".py"), module / "__init__.py") if p in files]
                if len(matches) != 1:
                    sys.exit(f"error: {source}:{node.lineno}: expected one selected module for {node.module}")
                dest = files[matches[0]]
                if dest not in seen:
                    seen.add(dest)
                    yield {"kind": "relation", "name": "jobs.Module.imports", "from": source,
                           "to": dest, "source_file": source, "line": node.lineno}
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for decorator in node.decorator_list:
                    fn = decorator.func if isinstance(decorator, ast.Call) else decorator
                    if isinstance(fn, ast.Name) and fn.id in decorators:
                        task = f"{source}#{node.name}"
                        at = {"source_file": source, "line": decorator.lineno}
                        yield {"kind": "entity", "type": "jobs.Task", "id": task, "attrs": {}, **at}
                        yield {"kind": "relation", "name": "jobs.Module.defines",
                               "from": source, "to": task, **at}
                        break


def main(request):
    if request["options"]:
        sys.exit("error: task-modules takes no options")
    rows = [{"kind": "header", "schema_version": 1}]
    for target in request["targets"]:
        rows.extend(package(target, request["project_root"]))
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(json.load(sys.stdin))
