"""Read a Django application's model and view declarations without importing it."""
import ast
import json
from pathlib import Path
import sys


def assignments(cls):
    return {n.targets[0].id: n.value for n in cls.body
            if isinstance(n, ast.Assign) and len(n.targets) == 1 and isinstance(n.targets[0], ast.Name)}


def subclasses(cls, base):
    return any(ast.unparse(b) == base for b in cls.bases)


def queryset(node):
    # Only the chain on this view. A join in a different method cannot cover this list.
    paths = set()
    while isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
        if node.func.attr in ("select_related", "prefetch_related"):
            if not node.args or node.keywords or any(not isinstance(a, ast.Constant)
                                                     or not isinstance(a.value, str) for a in node.args):
                raise ValueError(f"expected literal preload paths at line {node.lineno}")
            paths.update(a.value.split("__")[0] for a in node.args)
        node = node.func.value
    if not (isinstance(node, ast.Attribute) and node.attr == "objects" and isinstance(node.value, ast.Name)):
        raise ValueError("expected a queryset rooted at Model.objects")
    return node.value.id, paths


def reads(serializer, model, keys):
    meta, = (n for n in serializer.body if isinstance(n, ast.ClassDef) and n.name == "Meta")
    options = assignments(meta)
    if ast.unparse(options["model"]) != model:
        raise ValueError("queryset and serializer models differ")
    fields = ast.literal_eval(options["fields"])
    if not isinstance(fields, (list, tuple)):
        raise ValueError("expected explicit output fields")
    for name, field in assignments(serializer).items():
        if name not in fields or not isinstance(field, ast.Call):
            continue
        kwargs = {arg.arg: arg.value for arg in field.keywords}
        if "write_only" in kwargs and ast.literal_eval(kwargs["write_only"]):
            continue
        if "source" in kwargs:
            path = ast.literal_eval(kwargs["source"])
            key, dot, _ = path.partition(".")
            if dot and key in keys:
                yield name, key, field.lineno
        elif ast.unparse(field.func) == "serializers.SerializerMethodField":
            if field.args or "method_name" in kwargs:
                raise ValueError("expected the default getter")
            getter, = (n for n in serializer.body if isinstance(n, ast.FunctionDef)
                       and n.name == f"get_{name}")
            obj = getter.args.args[1].arg
            # One read per output field and foreign key, at its first direct access.
            first = {}
            for node in ast.walk(getter):
                if (isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name)
                        and node.value.id == obj and node.attr in keys):
                    first[node.attr] = min(node.lineno, first.get(node.attr, node.lineno))
            for key, line in sorted(first.items()):
                yield name, key, line


def foreign_keys(cls):
    return {name: call for name, call in assignments(cls).items()
            if isinstance(call, ast.Call) and ast.unparse(call.func) == "models.ForeignKey"}


def extract(target, root):
    classes = {}
    for path in sorted(target["files"]):
        source = Path(path).relative_to(root).as_posix()
        tree = ast.parse(Path(path).read_bytes(), filename=source)
        for cls in tree.body:
            if not isinstance(cls, ast.ClassDef):
                continue
            # A dataclass and an ORM model can share a short name in the same app.
            if not (foreign_keys(cls) or subclasses(cls, "viewsets.ModelViewSet")
                    or subclasses(cls, "serializers.ModelSerializer")):
                continue
            if cls.name in classes:
                raise ValueError(f"ambiguous class {cls.name}")
            classes[cls.name] = (source, cls)

    def entity(kind, name, path, line):
        label = f"{path}#{name}"
        rows.append({"kind": "entity", "id": label, "type": "drf." + kind, "attrs": {},
                     "source_file": path, "line": line})
        return label

    def link(name, left, right, path, line):
        rows.append({"kind": "relation", "name": "drf." + name, "from": left, "to": right,
                     "source_file": path, "line": line})

    rows, models, serializers = [], {}, {}
    for path, view in classes.values():
        if not subclasses(view, "viewsets.ModelViewSet"):
            continue
        config = assignments(view)
        query = config["queryset"]
        model, loaded = queryset(query)
        model_path, cls = classes[model]
        if model not in models:
            models[model] = {
                name: entity("ForeignKey", f"{model}.{name}", model_path, call.lineno)
                for name, call in foreign_keys(cls).items()
            }
        keys = models[model]
        owner = entity("View", view.name, path, view.lineno)
        for key in sorted(loaded & keys.keys()):
            link("View.loads", owner, keys[key], path, query.lineno)
        serializer = ast.unparse(config["serializer_class"])
        location, cls = classes[serializer]
        if not subclasses(cls, "serializers.ModelSerializer"):
            raise ValueError(f"expected ModelSerializer for {view.name}")
        if (serializer, model) not in serializers:
            fields = []
            for field, key, line in reads(cls, model, keys):
                read = entity("Read", f"{serializer}.{field}.{key}", location, line)
                link("Read.follows", read, keys[key], location, line)
                fields.append(read)
            serializers[serializer, model] = fields
        for read in serializers[serializer, model]:
            link("View.renders", owner, read, path, config["serializer_class"].lineno)
    return rows


def main(request):
    if request["options"]:
        sys.exit("error: drf takes no options")
    rows = [{"kind": "header", "schema_version": 1}]
    for target in request["targets"]:
        try:
            rows.extend(extract(target, request["project_root"]))
        except (OSError, SyntaxError, KeyError, TypeError, ValueError, IndexError) as exc:
            sys.exit(f"error: {target['path']}: {exc}")
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(json.load(sys.stdin))
