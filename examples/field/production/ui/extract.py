"""Classify paths without importing or executing TSX."""
import json
import sys
from pathlib import Path


def main(request):
    if request["options"]:
        sys.exit("error: component-files takes no options")
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for path in sorted(Path(f) for target in request["targets"] for f in target["files"]):
        rel = path.relative_to(request["project_root"]).as_posix()
        for suffix, role in ((".test.tsx", "test"), (".stories.tsx", "story"), (".tsx", "component")):
            if rel.endswith(suffix):
                print(json.dumps({
                    "kind": "entity", "type": "ui.File", "id": rel,
                    "attrs": {"key": rel.removesuffix(suffix), "role": role},
                    "source_file": rel, "line": 1,
                }))
                break


if __name__ == "__main__":
    main(json.load(sys.stdin))
