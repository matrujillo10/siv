"""Read the explicit Cargo workspace without invoking Cargo or compiling build scripts."""

import json
import os
from pathlib import Path
import sys
import tomllib


def member_graph(inputs):
    def read(path):
        if path not in inputs:
            raise ValueError(f"Expected explicit member manifest {path} in extraction target")
        with inputs[path].open("rb") as stream:
            return tomllib.load(stream)

    workspace = read(Path("Cargo.toml"))["workspace"]
    if workspace.get("exclude"):
        raise ValueError("Review Cargo exclusions before changing the explicit member inventory")
    names = {}
    manifests = {}
    for member in workspace["members"]:
        path = Path(member) / "Cargo.toml"
        manifests[path] = read(path)
        name = manifests[path]["package"]["name"]
        if name in names:
            raise ValueError(f"Duplicate workspace package {name}")
        names[name] = path

    edges = set()
    for owner, path in names.items():
        manifest = manifests[path]
        for table in (manifest, *manifest.get("target", {}).values()):
            for section in ("dependencies", "build-dependencies"):
                for alias, spec in table.get(section, {}).items():
                    base = path.parent
                    if isinstance(spec, dict) and spec.get("workspace"):
                        spec = workspace["dependencies"][alias]
                        base = Path(".")
                    dep = spec.get("package", alias) if isinstance(spec, dict) else alias
                    if isinstance(spec, dict) and "path" in spec:
                        source = Path(os.path.normpath(base / spec["path"] / "Cargo.toml"))
                        if names.get(dep) != source:
                            raise ValueError(f"{path}: {alias} does not resolve to member {dep} at {source}")
                    if dep in names:
                        edges.add((owner, dep))
    return names, edges


def main(request):
    root = Path(request["project_root"])
    inputs = {}
    for target in request["targets"]:
        for filename in target["files"]:
            path = Path(filename)
            inputs[path.relative_to(root)] = path
    names, edges = member_graph(inputs)
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for name, path in sorted(names.items()):
        print(json.dumps({
            "kind": "entity", "id": name, "type": "cargo.Member",
            "source_file": path.as_posix(), "line": 1,
            "attrs": {"name": name, "package": name, "language": "rust"},
        }))
    for owner, dep in sorted(edges):
        print(json.dumps({
            "kind": "relation", "name": "cargo.Member.depends", "from": owner, "to": dep,
            "source_file": names[owner].as_posix(), "line": 1,
        }))


if __name__ == "__main__":
    main(json.load(sys.stdin))
