"""Generate the command index from the CLI built for this source revision."""
import argparse
import difflib
import os
from pathlib import Path
import re
import subprocess
import sys

DOC = Path(__file__).resolve().parents[2] / "docs/reference/cli.md"
MARKER = "## Generated command index\n"


def generate(binary):
    def invoke(*args):
        # Stable argv[0] even for a renamed package or toolchain artifact.
        return subprocess.check_output(
            ["siv", *args], executable=str(binary), text=True,
            env={**os.environ, "NO_COLOR": "1", "COLUMNS": "120"},
        )

    def index(*path):
        help_text = invoke(*path, "--help")
        usage = re.search(r"^Usage: (.*(?:\n +siv .*)*)", help_text, re.M)
        options = re.findall(r"^ +(?:-\w, +)?(--[\w-]+(?: <[^>]+>)?)", help_text, re.M)
        if not usage or "--help" not in options:
            raise ValueError(f"Unrecognized help for siv {' '.join(path)}")
        yield usage[1]
        yield "  " + " ".join(opt for opt in options if not path or opt not in globals_)
        if "Commands:\n" in help_text:
            commands = help_text.split("Commands:\n", 1)[1].split("\n\n", 1)[0]
            names = re.findall(r"^  ([\w-]+) +", commands, re.M)
            if "help" not in names:
                raise ValueError(f"Unrecognized subcommand list for siv {' '.join(path)}")
            for name in names:
                if name != "help":
                    yield from index(*path, name)

    globals_ = {"--project <PROJECT>", "--format <FORMAT>", "--help"}
    version = invoke("--version").split()[1]
    lines = [line for line in index() if line.strip()]
    return (f"{MARKER}\nGenerated from `siv {version}` help for this checkout. "
            "Global options appear once. Use `siv <command> --help` for defaults, "
            "accepted values and short forms.\n\n```text\n"
            + "\n".join(lines) + "\n```\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    doc = DOC.read_text()
    if doc.count(MARKER) != 1:
        parser.error(f"Expected one {MARKER.strip()} heading at end of CLI guide")
    updated = doc.partition(MARKER)[0] + generate(args.binary.resolve())
    if args.check:
        if updated != doc:
            sys.stderr.writelines(difflib.unified_diff(doc.splitlines(True), updated.splitlines(True),
                                                      "cli.md", "compiled CLI"))
            parser.error("Regenerate with python3 .github/scripts/cli_reference.py target/debug/siv")
    else:
        DOC.write_text(updated)


if __name__ == "__main__":
    main()
