"""Read Maven project declarations and connect consecutive local dependencies."""
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path
from xml.etree.ElementTree import TreeBuilder
from xml.parsers import expat


def parse(file):
    """Build a namespace-aware tree and retain each element's opening line."""
    tree = TreeBuilder()
    lines = {}
    parser = expat.ParserCreate(namespace_separator="}")

    def tag(name):
        return name.removeprefix("http://maven.apache.org/POM/4.0.0}")

    def start(name, attrs):
        lines[tree.start(tag(name), attrs)] = parser.CurrentLineNumber

    def reject_doctype(*args):
        raise ValueError("POMs with a DOCTYPE are unsupported")

    parser.StartDoctypeDeclHandler = reject_doctype
    parser.StartElementHandler = start
    parser.EndElementHandler = lambda name: tree.end(tag(name))
    parser.CharacterDataHandler = tree.data
    with file.open("rb") as stream:
        parser.ParseFile(stream)
    project = tree.close()
    if project.tag != "project":
        raise ValueError("expected a Maven project")
    return project, lines


def field(node, name):
    return (node.findtext(name) or "").strip()


def dependencies(root, target):
    base = Path(target["path"])
    files = set(map(Path, target["files"]))
    pending = [base / "pom.xml"]
    visited = set()
    projects = set()
    declarations = []
    revision = ""
    while pending:
        file = pending.pop()
        path = file.relative_to(root).as_posix()
        line = 1
        try:
            if file not in files or file in visited:
                raise ValueError("missing or repeated module POM")
            visited.add(file)
            pom, lines = parse(file)
            for module in pom.findall("modules/module"):
                line = lines[module]
                name = (module.text or "").strip()
                directory = Path(name)
                if (not name or directory.is_absolute() or ".." in directory.parts
                        or "$" in name or "\\" in name):
                    raise ValueError(f"unsupported module directory {name!r}")
                pending.append(file.parent / directory / "pom.xml")

            line = lines[pom]
            default = field(pom, "properties/revision")
            if file == base / "pom.xml":
                revision = default
            elif default and default != revision:
                raise ValueError("inconsistent revision properties")
            group = field(pom, "groupId") or field(pom, "parent/groupId")
            parent_version = field(pom, "parent/version")
            version = field(pom, "version") or parent_version
            owner = (group, field(pom, "artifactId"), version)
            if not all(owner) or owner in projects:
                raise ValueError(f"incomplete or duplicate project {owner}")
            projects.add(owner)

            counts = Counter()
            for dep in pom.findall("dependencies/dependency"):
                line = lines[dep]
                g, a, v = (field(dep, k) for k in ("groupId", "artifactId", "version"))
                if not g or not a:
                    raise ValueError("dependency needs groupId and artifactId")
                if g == "${project.groupId}":
                    g = group
                if v == "${project.version}":
                    v = version
                elif v == "${project.parent.version}":
                    v = parent_version
                counts[g, a] += 1
                key = f"{path}#{g}:{a}"
                if counts[g, a] > 1:
                    key += f"#{counts[g, a]}"
                declarations.append((owner, (g, a, v), key, path, line))
        except (OSError, ValueError, expat.ExpatError) as exc:
            raise ValueError(f"{path}:{getattr(exc, 'lineno', line)}: {exc}") from exc

    # Match only literal coordinates or the same symbolic reactor revision.
    def concrete(gav):
        group, artifact, version = gav
        if version == "${revision}":
            version = revision
        return version and "$" not in group + artifact + version and not version.startswith(("[", "("))

    local_projects = {p for p in projects if concrete(p)}
    outgoing = defaultdict(list)
    edges = []
    for owner, dest, key, path, line in declarations:
        local = owner != dest and owner in local_projects and dest in local_projects
        site = {"source_file": path, "line": line}
        yield {
            "kind": "entity", "type": "maven.Dependency", "id": key, **site,
            "attrs": {"owner": ":".join(owner), "target": ":".join(dest), "local": local},
        }
        if local:
            outgoing[owner].append(key)
            edges.append((key, dest, site))

    for key, dest, site in edges:
        for following in outgoing[dest]:
            yield {
                "kind": "relation", "name": "maven.Dependency.precedes",
                "from": key, "to": following, **site,
            }


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        if request["options"] != {}:
            raise ValueError("pom.xml:1: this extractor takes no options")
        facts = [f for t in request["targets"] for f in dependencies(request["project_root"], t)]
    except (KeyError, TypeError, ValueError) as exc:
        sys.exit(f"error: {exc}")
    print(json.dumps({"kind": "header", "schema_version": 1}))
    for fact in sorted(facts, key=lambda f: (f["kind"], f.get("id"), f.get("from"), f.get("to"))):
        print(json.dumps(fact))
