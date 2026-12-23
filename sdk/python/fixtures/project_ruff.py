"""Project one pinned synthetic Ruff sample. Never emit raw rule documentation."""
import hashlib
import json
from pathlib import Path
import sys


EXPECTED = "4cf0ccdbcda4c86a4c5dd1f0c0783c47bdd7735a4318ea2ce30fcf6b8ace39d3"
RULE_IDS = {"F401", "E702", "F841"}


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("Duplicate JSON key")
    return obj


def fields(obj, keep, discard=()):
    """Copy allowed keys in a stable order. Never pass through unknown keys."""
    if not isinstance(obj, dict) or not set(keep) <= obj.keys() or obj.keys() - set(keep) - set(discard):
        raise ValueError("Unexpected or missing Ruff field")
    return {key: obj[key] for key in keep}


def single(items):
    if not isinstance(items, list) or len(items) != 1:
        raise ValueError("Expected one run and one location per result")
    return items[0]


def check_ids(items, key):
    if not isinstance(items, list) or any(
        not isinstance(item, dict) or not isinstance(item.get(key), str) for item in items
    ):
        raise ValueError("Missing Ruff rule or result ID")
    if len(items) != len(RULE_IDS) or {item[key] for item in items} != RULE_IDS:
        raise ValueError("Unexpected or duplicate Ruff rules or results")


def rule_entry(rule):
    out = fields(rule, ("id", "defaultConfiguration", "helpUri"),
                 ("shortDescription", "fullDescription", "help", "properties"))
    out["defaultConfiguration"] = fields(out["defaultConfiguration"], ("enabled", "level"))
    return out


def finding(result, root):
    out = fields(result, ("level", "locations", "message", "ruleId"), ("fixes",))
    out["message"] = fields(out["message"], ("text",))
    loc = fields(single(out["locations"]), ("physicalLocation",))
    physical = fields(loc["physicalLocation"], ("artifactLocation", "region"))
    artifact = fields(physical["artifactLocation"], ("uri",))
    if artifact["uri"] != (root / "app/api.py").as_uri():
        raise ValueError("Unexpected Ruff source URI")
    artifact["uri"] = "file:///tmp/siv-fixture-sample/app/api.py"
    physical["artifactLocation"] = artifact
    physical["region"] = fields(physical["region"], ("endColumn", "endLine", "startColumn", "startLine"))
    out["locations"] = [{"physicalLocation": physical}]
    return out


def encode(doc):
    return (json.dumps(doc, indent=2, allow_nan=False) + "\n").encode("utf-8")


def project(doc, root):
    clean = fields(doc, ("$schema", "runs", "version"))
    run = fields(single(clean["runs"]), ("results", "tool"))
    tool = fields(run["tool"], ("driver",))
    driver = fields(tool["driver"], ("informationUri", "name", "rules", "version"))
    if driver["name"] != "ruff" or driver["version"] != "0.17.8":
        raise ValueError("Unexpected Ruff version or driver")
    check_ids(driver["rules"], "id")
    check_ids(run["results"], "ruleId")
    driver["rules"] = [rule_entry(rule) for rule in driver["rules"]]
    run["results"] = [finding(result, root) for result in run["results"]]
    run["tool"] = {"driver": driver}
    clean["runs"] = [run]
    # Also reject drift inside allowed fields, including messages, links and spans.
    if hashlib.sha256(encode(clean)).hexdigest() != EXPECTED:
        raise ValueError("Ruff sample changed. Review the projected diagnostics and metadata")
    return clean


if __name__ == "__main__":
    raw = json.load(sys.stdin.buffer, object_pairs_hook=unique_object)
    sys.stdout.buffer.write(encode(project(raw, Path(sys.argv[1]))))
