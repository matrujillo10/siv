"""Join consecutive required path dependencies without invoking Cargo."""
import json
import os
import sys
import tomllib
from collections import defaultdict
from pathlib import Path


def member_dirs(workspace, files):
    selected = set()
    literals = set()
    for raw in workspace["members"]:
        pattern = Path(raw)
        if (pattern.is_absolute() or ".." in pattern.parts
                or any(c in p for p in pattern.parts if p != "*" for c in "*?[]\\")):
            raise ValueError(f"unsupported member pattern {raw!r}")
        candidates = {d for d in files if len(d.parts) == len(pattern.parts)
                      and all(p == "*" or x == p for x, p in zip(d.parts, pattern.parts))}
        if not candidates:
            raise ValueError(f"no manifest for {raw!r}")
        if "*" not in pattern.parts:
            literals.add(pattern)
        selected.update(candidates)
    for raw in workspace.get("exclude", []):
        path = Path(raw)
        if path.is_absolute() or ".." in path.parts or any(c in raw for c in "*?[]\\"):
            raise ValueError(f"unsupported exclusion {raw!r}")
        # An explicit member wins over an exclusion, even if a glob also selected it.
        selected = {d for d in selected if not d.is_relative_to(path)
                    or any(d.is_relative_to(member) for member in literals)}
    return selected


def locations(text, remaining):
    # tomllib gives no source positions. Find the first complete TOML prefix
    # containing each entire value, including dotted keys and nested tables.
    result = {}
    if not remaining:
        return result
    prefix = ""
    for number, line in enumerate(text.split("\n"), 1):
        prefix += line + "\n"
        try:
            doc = tomllib.loads(prefix)
        except tomllib.TOMLDecodeError:
            continue
        for (section, key), value in list(remaining.items()):
            if doc.get(section, {}).get(key) == value:
                result[section, key] = number
                del remaining[section, key]
        if not remaining:
            return result
    raise ValueError("could not locate the declared dependencies")


def references(member, doc, shared, packages):
    for section in ("dependencies", "build-dependencies"):
        for alias, raw in doc.get(section, {}).items():
            if not isinstance(raw, dict) or raw.get("optional", False):
                continue
            inherited = raw.get("workspace", False)
            spec = shared[alias] if inherited else raw
            if not isinstance(spec, dict) or "path" not in spec:
                continue
            path = Path(spec["path"])
            if path.is_absolute() or "\\" in spec["path"]:
                raise ValueError(f"unsupported dependency path for {alias!r}")
            # A path inherited from [workspace.dependencies] starts at the root.
            dest = Path(os.path.normpath(path if inherited else member / path))
            if dest not in packages or dest == member:
                continue
            name = packages[dest][0]
            if spec.get("package", alias) != name:
                raise ValueError(f"mismatched package for {alias!r}")
            yield (section, alias), (dest, name, inherited)


def extract(root, target):
    base = Path(target["path"])
    files = {p.relative_to(base).parent: p for p in map(Path, target["files"])}
    current = base / "Cargo.toml"
    try:
        top = tomllib.loads(files[Path(".")].read_text(encoding="utf-8-sig"))
        workspace = top["workspace"]
        members = member_dirs(workspace, files)
        if "package" in top:
            members.add(Path("."))
        packages = {}
        for member in sorted(members):
            current = files[member]
            text = current.read_text(encoding="utf-8-sig")
            doc = tomllib.loads(text)
            packages[member] = (doc["package"]["name"], doc, text)

        entries = []
        outgoing = defaultdict(list)
        for member, (owner, doc, text) in packages.items():
            current = files[member]
            path = current.relative_to(root).as_posix()
            local = dict(references(member, doc, workspace.get("dependencies", {}), packages))
            lines = locations(text, {k: doc[k[0]][k[1]] for k in local})
            for (section, alias), (dest, name, inherited) in local.items():
                key = f"{path}#{section}/{alias}"
                at = {"source_file": path, "line": lines[section, alias]}
                yield {
                    "kind": "entity", "type": "cargo.PathDependency", "id": key, **at,
                    "attrs": {"owner": owner, "dependency": name,
                              "section": section, "inherited": inherited},
                }
                entries.append((dest, key, at))
                outgoing[member].append(key)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        raise ValueError(f"{current.relative_to(root).as_posix()}:1: {exc}") from exc

    for dest, key, at in entries:
        for following in outgoing[dest]:
            yield {
                "kind": "relation", "name": "cargo.PathDependency.followed_by",
                "from": key, "to": following, **at,
            }


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        if request["options"] != {}:
            raise ValueError("Cargo.toml:1: this extractor takes no options")
        facts = [f for t in request["targets"] for f in extract(request["project_root"], t)]
    except (KeyError, TypeError, ValueError) as exc:
        sys.exit(f"error: {exc}")
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for fact in sorted(facts, key=lambda f: (f["kind"], f.get("id"), f.get("from"), f.get("to"))):
        print(json.dumps(fact))
