"""Read job constants, local calls and pool declarations. Never import the jobs."""
import ast
import json
import sys
import tomllib
from pathlib import Path

FIELDS = {"POOL": str, "TIMEOUT_S": int, "LEASE_S": int}
FUNCTION = (ast.FunctionDef, ast.AsyncFunctionDef)


def entity(fact_type, key, path, line, **attrs):
    return {"kind": "entity", "type": fact_type, "id": key, "attrs": attrs,
            "source_file": path, "line": line}


def pools(path, data):
    config = tomllib.loads(data.decode("utf-8"))
    table = config.get("pools")
    if set(config) != {"pools"} or not isinstance(table, dict) or not table:
        raise ValueError("expected a nonempty [pools] table")
    for name, settings in sorted(table.items()):
        if (not name or not isinstance(settings, dict) or set(settings) != {"limit_s", "request_s"}
                or any(type(value) is not int for value in settings.values())):
            raise ValueError(f"expected integer limit_s and request_s for pool {name}")
        # tomllib has no source spans. Point to the document and keep the pool name in the ID.
        yield entity("config.Pool", f"{path}#{name}", path, 1, name=name, **settings)


class InvalidSetting(ValueError):
    def __init__(self, message, node):
        super().__init__(message)
        self.lineno = node.lineno


class Calls(ast.NodeVisitor):
    """Model loop bodies separately so a bulk read before a loop stays outside it."""

    def __init__(self, path, functions):
        self.path = path
        self.functions = functions
        self.facts = []
        self.edges = set()
        self.caller = None

    def body(self, caller, statements):
        previous = self.caller
        self.caller = caller
        for stmt in statements:
            self.visit(stmt)
        self.caller = previous

    def edge(self, target, node):
        pair = (self.caller, target)
        if pair not in self.edges:
            self.edges.add(pair)
            self.facts.append({"kind": "relation", "name": "py.Step.calls",
                               "from": self.caller, "to": target,
                               "source_file": self.path, "line": node.lineno})

    def step(self, kind, node):
        target = f"{self.path}#{kind}:{node.lineno}:{node.col_offset}"
        self.facts.append(entity("py.Step", target, self.path, node.lineno, kind=kind))
        self.edge(target, node)
        return target

    def visit_For(self, node):
        self.visit(node.iter)
        self.body(self.step("loop", node), node.body)
        for stmt in node.orelse:
            self.visit(stmt)

    visit_AsyncFor = visit_For

    def visit_Call(self, node):
        fn = node.func
        if isinstance(fn, ast.Name) and fn.id in self.functions:
            self.edge(f"{self.path}#{fn.id}", node)
        elif (isinstance(fn, ast.Attribute) and isinstance(fn.value, ast.Name)
              and fn.value.id == "db" and fn.attr in ("fetch", "fetch_many")):
            self.step("read", node)
        self.generic_visit(node)

    def visit_FunctionDef(self, node):
        # A nested definition by itself does not execute its body.
        pass

    visit_AsyncFunctionDef = visit_ClassDef = visit_Lambda = visit_FunctionDef


def job(path, data):
    module = ast.parse(data, filename=path)
    values = {}
    functions = {}
    for stmt in module.body:
        if isinstance(stmt, FUNCTION):
            if stmt.name in functions:
                raise InvalidSetting(f"duplicate function {stmt.name}", stmt)
            functions[stmt.name] = stmt
            continue
        if isinstance(stmt, (ast.Import, ast.ImportFrom)) or (
            isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Constant)
        ):
            continue
        if (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1
                and isinstance(stmt.targets[0], ast.Name) and stmt.targets[0].id in FIELDS):
            name = stmt.targets[0].id
            if (name in values or not isinstance(stmt.value, ast.Constant)
                    or type(stmt.value.value) is not FIELDS[name]):
                raise InvalidSetting(f"expected one literal {name}", stmt)
            values[name] = stmt
        else:
            raise InvalidSetting("expected literal settings, imports or functions", stmt)
    if values.keys() != FIELDS.keys():
        raise ValueError(f"missing literal job settings: {sorted(FIELDS.keys() - values.keys())}")
    yield entity("py.Job", path, path, values["TIMEOUT_S"].lineno,
                 **{key.lower(): stmt.value.value for key, stmt in values.items()})
    graph = Calls(path, functions)
    for name, fn in functions.items():
        key = f"{path}#{name}"
        yield entity("py.Step", key, path, fn.lineno, kind="function")
        graph.body(key, fn.body)
    yield from graph.facts


def main(request):
    if request["options"]:
        sys.exit("error: worker-inputs takes no options")
    rows = [{"kind": "header", "schema_version": 1}]
    for path in sorted(Path(f) for target in request["targets"] for f in target["files"]):
        relative = path.relative_to(request["project_root"]).as_posix()
        parse = pools if path.name == "pools.toml" else job
        try:
            rows.extend(parse(relative, path.read_bytes()))
        except (OSError, ValueError, SyntaxError, RecursionError) as exc:
            sys.exit(f"error: {relative}:{getattr(exc, 'lineno', 1)}: {exc}")
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(json.load(sys.stdin))
