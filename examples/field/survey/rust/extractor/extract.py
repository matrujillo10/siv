"""Observe lint tables in explicitly selected Cargo manifests without running Cargo."""
import json
import sys
import tomllib
from fnmatch import fnmatchcase
from pathlib import Path


def paths(workspace, key):
    values = workspace.get(key, [])
    if not isinstance(values, list):
        raise ValueError(f"workspace.{key} must be a list")
    for value in values:
        if not isinstance(value, str) or not value:
            raise ValueError(f"invalid workspace.{key} path {value!r}")
        path = Path(value)
        if (path.is_absolute() or ".." in path.parts or "**" in value
                or any(c in value for c in "[]\\")
                or (key == "exclude" and any(c in value for c in "*?"))):
            raise ValueError(f"unsupported workspace.{key} path {value!r}")
        yield path


def member_dirs(workspace, inputs):
    exclusions = list(paths(workspace, "exclude"))
    literals = set()
    selected = set()
    for pattern in paths(workspace, "members"):
        if not any(c in pattern.as_posix() for c in "*?"):
            if pattern not in inputs:
                raise ValueError(f"no manifest for workspace member {pattern}")
            literals.add(pattern)
            continue
        # Anchor globs to the workspace root. A '*' never consumes a slash.
        matches = {
            d for d in inputs if len(d.parts) == len(pattern.parts)
            and all(fnmatchcase(p, g) for p, g in zip(d.parts, pattern.parts))
        }
        if not matches:
            raise ValueError(f"no manifest for workspace member {pattern}")
        selected.update(matches)
    # Cargo gives literal member paths precedence over exclusions.
    return literals | {
        d for d in selected if not any(d.is_relative_to(e) for e in exclusions)
        or any(d.is_relative_to(m) for m in literals)
    }


def lint_table(manifest):
    if "lints" not in manifest:
        return "Missing"
    table = manifest["lints"]
    if not isinstance(table, dict):
        raise ValueError("lints must be a table")
    if "workspace" in table:
        if table["workspace"] is not True or len(table) != 1:
            raise ValueError("expected workspace = true without local overrides")
        return "Inherited"
    return "Local" if table else "Empty"


def extract(root, target):
    base = Path(target["path"])
    inputs = {p.relative_to(base).parent: p for p in map(Path, target["files"])
              if p.name == "Cargo.toml"}
    current = base / "Cargo.toml"
    try:
        if Path(".") not in inputs:
            raise ValueError("expected workspace Cargo.toml in target")
        top = tomllib.loads(current.read_text(encoding="utf-8-sig"))
        workspace = top.get("workspace")
        if not isinstance(workspace, dict):
            raise ValueError("expected a [workspace] table")
        if not isinstance(workspace.get("lints", {}), dict):
            raise ValueError("workspace.lints must be a table")
        members = member_dirs(workspace, inputs)
        if "package" in top:
            members.add(Path("."))
        if not members:
            raise ValueError("workspace has no selected packages")
        names = set()
        for directory in sorted(members):
            current = inputs[directory]
            manifest = top if directory == Path(".") else tomllib.loads(
                current.read_text(encoding="utf-8-sig"))
            if directory.parts and "workspace" in manifest:
                raise ValueError("nested workspace in selected member")
            name = manifest["package"]["name"]
            if not isinstance(name, str) or not name or name in names:
                raise ValueError(f"invalid or duplicate package name {name!r}")
            names.add(name)
            path = current.relative_to(root).as_posix()
            yield {
                "kind": "entity", "type": "cargo.Package", "id": path,
                "source_file": path, "line": 1,
                "attrs": {
                    "name": name,
                    "path": current.relative_to(base).as_posix(),
                    "workspace_lints": "lints" in workspace,
                    "lint_table": lint_table(manifest),
                },
            }
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise ValueError(f"{current.relative_to(root).as_posix()}:1: {exc}") from exc


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        if request["options"] != {}:
            raise ValueError("Cargo.toml:1: this extractor takes no options")
        facts = [f for t in request["targets"] for f in extract(request["project_root"], t)]
    except (KeyError, TypeError, ValueError) as exc:
        sys.exit(f"error: {exc}")
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for fact in sorted(facts, key=lambda f: f["id"]):
        print(json.dumps(fact))
