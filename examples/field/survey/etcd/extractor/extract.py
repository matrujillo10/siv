"""Match namespaced PDB selectors against pod template labels in rendered JSON."""
import json
from pathlib import Path
import sys


def extract(target, root):
    rows, budgets, templates = [], [], []
    for name in sorted(target["files"]):
        path = Path(name)
        source = path.relative_to(root).as_posix()
        obj = json.loads(path.read_bytes())
        kind, spec, meta = obj["kind"], obj["spec"], obj["metadata"]
        namespace = meta["namespace"]
        if not isinstance(namespace, str) or not namespace:
            raise ValueError(f"{source}: expected an explicit namespace")
        uid = f"{source}#{namespace}/{kind}/{meta['name']}"
        if kind == "PodDisruptionBudget":
            selector = spec["selector"]
            if (obj["apiVersion"] != "policy/v1" or set(selector) != {"matchLabels"}
                    or not isinstance(selector["matchLabels"], dict) or not selector["matchLabels"]):
                raise ValueError(f"{source}: expected policy/v1 with nonempty matchLabels only")
            budgets.append((uid, namespace, selector["matchLabels"], source))
            entity, attrs = "pods.Budget", {}
        elif kind in ("StatefulSet", "CronJob"):
            if kind == "CronJob":
                spec = spec["jobTemplate"]["spec"]
            labels = spec["template"]["metadata"].get("labels", {})
            templates.append((uid, namespace, labels))
            entity, attrs = "pods.Template", {"kind": kind}
        else:
            raise ValueError(f"{source}: unsupported kind {kind}")
        rows.append({"kind": "entity", "id": uid, "type": entity, "attrs": attrs,
                     "source_file": source, "line": 1})

    for budget, ns, selector, source in budgets:
        for template, namespace, labels in templates:
            if ns == namespace and selector.items() <= labels.items():
                rows.append({"kind": "relation", "name": "pods.Budget.selects",
                             "from": budget, "to": template, "source_file": source, "line": 1})
    return rows


def main(request):
    if request["options"]:
        sys.exit("error: pods takes no options")
    rows = [{"kind": "header", "schema_version": 1}]
    for target in request["targets"]:
        try:
            rows.extend(extract(target, request["project_root"]))
        except (OSError, KeyError, TypeError, ValueError, AttributeError) as exc:
            sys.exit(f"error: {target['path']}: {exc}")
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(json.load(sys.stdin))
