"""Read two literal declarations per file without importing a migration."""
import ast
import json
from pathlib import Path
import sys


def metadata(path):
    fields = {}
    for node in ast.parse(path.read_bytes(), filename=str(path)).body:
        if not (isinstance(node, ast.Assign) and len(node.targets) == 1
                and isinstance(node.targets[0], ast.Name)):
            raise ValueError("expected only revision and down_revision assignments")
        name = node.targets[0].id
        if name not in ("revision", "down_revision") or name in fields:
            raise ValueError(f"unknown or repeated field {name}")
        fields[name] = node
    if len(fields) != 2:
        raise ValueError("both revision and down_revision are required")
    revision = ast.literal_eval(fields["revision"].value)
    parent = ast.literal_eval(fields["down_revision"].value)
    parents = () if parent is None else (parent,) if isinstance(parent, str) else parent
    if not isinstance(parents, tuple) or (parent is not None and not parents):
        raise ValueError("expected None, an ID or a nonempty tuple of IDs")
    if not all(isinstance(key, str) and key.strip() for key in (revision, *parents)):
        raise ValueError("expected nonempty string IDs")
    if len(set(parents)) != len(parents):
        raise ValueError("duplicate parent")
    return revision, parents, fields["revision"].lineno, fields["down_revision"].lineno


def main(request):
    if request["options"]:
        sys.exit("error: revision-files takes no options")
    seen = set()
    rows = [{"kind": "header", "schema_version": 1}]
    for path in sorted(Path(f) for target in request["targets"] for f in target["files"]):
        source = path.relative_to(request["project_root"]).as_posix()
        try:
            revision, parents, line, edge_line = metadata(path)
        except (OSError, ValueError, SyntaxError, RecursionError) as exc:
            sys.exit(f"error: {source}: {exc}")
        if revision in seen:
            sys.exit(f"error: {source}: duplicate revision {revision}")
        seen.add(revision)
        rows.append({"kind": "entity", "type": "history.Revision", "id": revision,
                     "attrs": {}, "source_file": source, "line": line})
        for parent in parents:
            rows.append({"kind": "relation", "name": "history.Revision.parent",
                         "from": revision, "to": parent, "source_file": source, "line": edge_line})
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(json.load(sys.stdin))
