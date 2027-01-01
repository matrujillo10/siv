"""Read npm manifests independently. The SIV rule joins declarations by name."""
import json
import sys
from pathlib import Path


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate key {key!r}")
        obj[key] = value
    return obj


def invalid_constant(value):
    raise ValueError(f"invalid JSON constant {value}")


def positions(text, obj, start=0):
    """Locate members of an already validated JSON object, in decoder order."""
    decoder = json.JSONDecoder()
    pos = text.index("{", start) + 1
    for key in obj:
        key_start = text.index('"', pos)
        decoded, end = decoder.raw_decode(text, key_start)
        if decoded != key:
            raise ValueError(f"could not locate key {key!r}")
        pos = text.index(":", end) + 1
        while text[pos].isspace():
            pos += 1
        yield key, key_start, pos
        # The JSON decoder skips the entire value, including nested objects.
        _, pos = decoder.raw_decode(text, pos)


def dependencies(text, obj, path):
    entries = obj.get("dependencies", {})
    optional = obj.get("optionalDependencies", {})
    for table in (entries, optional):
        if not isinstance(table, dict) or any(not k or not isinstance(v, str)
                                              for k, v in table.items()):
            raise ValueError("expected a dependency map of package names to strings")
    if "bundleDependencies" in obj and "bundledDependencies" in obj:
        raise ValueError("ambiguous bundleDependencies and bundledDependencies")
    bundles = obj.get("bundleDependencies", obj.get("bundledDependencies", []))
    if isinstance(bundles, bool):
        bundles = entries if bundles else []
    elif not isinstance(bundles, list) or not all(isinstance(v, str) for v in bundles):
        raise ValueError("expected bundled names or a boolean")

    if not entries:
        return
    start = next(pos for k, _, pos in positions(text, obj) if k == "dependencies")
    for name, offset, _ in positions(text, entries, start):
        at = {"source_file": path, "line": text.count("\n", 0, offset) + 1}
        key = f"{path}#dependencies/{name}"
        yield {
            "kind": "entity", "type": "npm.Dependency", "id": key, **at,
            "attrs": {"name": name, "spec": entries[name], "optional": name in optional,
                      "bundled": name in bundles},
        }
        yield {"kind": "relation", "name": "npm.Manifest.declares",
               "from": path, "to": key, **at}


def manifest(text, path):
    obj = json.loads(text, object_pairs_hook=unique_object, parse_constant=invalid_constant)
    if not isinstance(obj, dict) or not isinstance(obj.get("name"), str) or not obj["name"]:
        raise ValueError("expected a named package")
    attrs = {"name": obj["name"], "private": obj.get("private", False)}
    if not isinstance(attrs["private"], bool):
        raise ValueError("expected a boolean private flag")
    if "version" in obj:
        if not isinstance(obj["version"], str):
            raise ValueError("expected a string version")
        attrs["version"] = obj["version"]
    yield {"kind": "entity", "type": "npm.Manifest", "id": path,
           "source_file": path, "line": 1, "attrs": attrs}
    yield from dependencies(text, obj, path)


def main(request):
    if request["options"] != {}:
        sys.exit("error: package.json:1: this extractor takes no options")
    facts = []
    files = (p for target in request["targets"] for p in target["files"])
    for filename in sorted(files):
        path = Path(filename)
        relative = path.relative_to(request["project_root"]).as_posix()
        try:
            facts.extend(manifest(path.read_text(encoding="utf-8-sig"), relative))
        except (OSError, ValueError, RecursionError) as exc:
            sys.exit(f"error: {relative}:{getattr(exc, 'lineno', 1)}: {exc}")
    print('{"kind":"header","schema_version":1}')
    for fact in facts:
        print(json.dumps(fact))


if __name__ == "__main__":
    main(json.load(sys.stdin))
