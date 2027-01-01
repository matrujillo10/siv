"""Apply the gallery's companion rules to a second UI without importing any of its code."""
import argparse
import os
from pathlib import Path
import shutil
import tempfile

import run


GALLERY = run.ROOT.parent / "production"
REV = "62940d8feac0aba6421bb48dbc29290d3e675038"
PREFIX = "packages/eui/src/components/"
TREE = "4bc77d566bed0ddd5d1c2651ec091aeadf05730233cd4f405e60e99b823c0a9c"


def consumer(project):
    # Use the complete published package. This consumer has its own scope and no exceptions.
    for folder in ("ui", "policy"):
        shutil.copytree(GALLERY / folder, project / folder,
                        ignore=shutil.ignore_patterns(".siv", "__pycache__"))
    config = project / "siv"
    config.mkdir()
    (config / "deps.toml").write_text("""[rulesets]
release-contracts = { path = "../policy" }
[extractors]
component-files = { path = "../ui" }
""")
    (config / "runtime.toml").write_text('[extractors.component-files]\ntargets = ["source"]\n')
    (config / "binder.siv").write_text("""binder widgets {
  bind components: ui.File where role == "component" as Release.Component
  bind tests: ui.File where role == "test" as Release.Test
  bind stories: ui.File where role == "story" as Release.Story
}
""")
    (config / "ruleset.siv").write_text("""ruleset widgets {
  use release.test
  use release.story
}
""")
    siv = run.cli(project, os.environ.copy())
    if siv("check", "--strict")["rules_checked"] != 2:
        raise AssertionError("Expected both companion rules")
    for package in ("ui", "policy"):
        if not siv("certify", package)["certified"]:
            raise AssertionError(f"Could not certify {package}")
    return siv


def verify(siv, source, label, expected):
    # Independently compute the complete sets of paths, including for the broad selection.
    files = {p.relative_to(source.parent).as_posix() for p in source.rglob("*.tsx")}
    suffixes = {"release.test": ".test.tsx", "release.story": ".stories.tsx"}
    subjects = {p for p in files if not p.endswith(tuple(suffixes.values()))}
    missing = {rule: {p for p in subjects if p[:-4] + suffix not in files}
               for rule, suffix in suffixes.items()}
    tests, stories = missing.values()
    counts = len(files), len(subjects), len(tests), len(stories), len(tests | stories)
    if counts != expected:
        raise AssertionError(f"{label}: {counts} != {expected}")
    for flags in ((), ("--no-cache",)):
        report = siv("run", "--profile", *flags, code=int(any(missing.values())))
        runtime, = report["profile"]["extractors"]
        rules = {r["rule"]: r for r in report["verdicts"]}
        if (report["l1"]["status"] != "pass" or runtime["files"] != len(files)
                or runtime["entities"] != len(files) or rules.keys() != missing.keys()):
            raise AssertionError(f"{label}: unexpected coverage")
        for rule, paths in missing.items():
            row = rules[rule]
            hits = sorted((f["entity_id"], f["source_file"], f["line"]) for f in row["findings"])
            if (row["status"] != ("FAIL" if paths else "PASS")
                    or row["entities_evaluated"] != len(subjects)
                    or hits != sorted((p, p, 1) for p in paths)):
                raise AssertionError(f"{label}: unexpected {rule} result")
    print(f"{label} · {len(files)} files · {len(subjects)} subjects · "
          f"missing exact test {len(tests)} · missing exact story {len(stories)}")


def exercise(temp, eui):
    project = temp / "project"
    siv = consumer(project)
    source = project / "source"
    if not eui:
        shutil.copytree(GALLERY / "app/widgets", source)
        verify(siv, source, "Gallery without approvals", (7, 3, 1, 1, 2))
        return

    original = temp / "original"
    run.fetch("elastic/eui", {"rev": REV},
              lambda p: p.startswith(PREFIX) and p.endswith(".tsx"), original, None)
    if run.inputs(original, run.inventory(original))["sha256"] != TREE:
        raise ValueError("Selected inputs differ from the study")
    root = source / PREFIX
    shutil.copytree(original / PREFIX / "badge", root / "badge")
    verify(siv, source, "Badge family", (12, 4, 0, 0, 0))
    shutil.copytree(original / PREFIX / "text_diff", root / "text_diff")
    verify(siv, source, "Add the hook", (15, 5, 1, 0, 1))
    test = root / "text_diff/text-diff.test.tsx"
    test.rename(test.with_name("text_diff.test.tsx"))
    verify(siv, source, "Rename just its test", (15, 5, 0, 0, 0))
    shutil.rmtree(source)
    original.rename(source)
    verify(siv, source, "Full unmodified selection", (1548, 999, 698, 768, 785))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--eui", action="store_true", help="stream the pinned EUI archive")
    with tempfile.TemporaryDirectory() as work:
        exercise(Path(work), parser.parse_args().eui)
