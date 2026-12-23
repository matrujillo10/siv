#!/usr/bin/env bash
# Staging harness for the synthetic SDK tests. Use the stand-ins in TestFixtureRegeneration.
# A live Ruff run is not expected to reproduce the pinned synthetic messages.
#
# Use a fresh temporary directory. Only the fixture URI uses the canonical path.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(mktemp -d "${TMPDIR:-/tmp}/siv-fixture.XXXXXXXX")"
ROOT="$(cd "$ROOT" && pwd -P)"
trap 'rm -rf -- "$ROOT"' EXIT
cp -R "$HERE/sample/." "$ROOT/"
cd "$ROOT"
OUT="$ROOT/output"
mkdir "$OUT"

# Check Ruff before replacing any fixture. Only the validated projection reaches disk.
set +e
ruff check --isolated --no-cache --select F,B,E --output-format sarif app web |
  python3 -IB "$HERE/project_ruff.py" "$ROOT" > "$OUT/ruff.sarif"
codes=("${PIPESTATUS[@]}")
set -e
if [[ "${codes[0]}" != 1 || "${codes[1]}" != 0 ]]; then
  echo "Unexpected Ruff or projection status (${codes[*]})" >&2
  exit 1
fi

# --- ast-grep (paths are relative to the working directory) ---------------------------------
ast-grep run --pattern 'httpx.AsyncClient($$$ARGS)' --lang python --json=stream app \
  > "$OUT/astgrep-run-python.stream.jsonl"
ast-grep run --pattern 'requests.post($$$ARGS)' --lang python --json=compact app \
  > "$OUT/astgrep-run-python-multiarg.compact.json"
ast-grep run --pattern 'requests.get($URL, $$$REST)' --lang python --json=pretty app \
  > "$OUT/astgrep-run-python-metavars.pretty.json"
ast-grep run --pattern 'fetch($URL, $$$REST)' --lang ts --json=stream web \
  > "$OUT/astgrep-run-typescript.stream.jsonl"
ast-grep scan --rule rules/fetch-without-timeout.yml --json=stream app \
  > "$OUT/astgrep-scan-rule.stream.jsonl"
# The SDK allows exit 0 or 1. Require corroborating output in both formats.
python3 -IB - "$OUT" <<'PYTHON'
import json, subprocess, sys
from pathlib import Path

out = Path(sys.argv[1])
cmd = ["ast-grep", "run", "--pattern", "nothing_matches_this($$$A)", "--lang", "python"]
status = set()
for fmt, suffix in (("stream", "stream.jsonl"), ("compact", "compact.json")):
    proc = subprocess.run([*cmd, "--json=" + fmt, "app"], capture_output=True)
    status.add(proc.returncode)
    if proc.returncode not in (0, 1) or proc.stderr or len(status) != 1:
        sys.stderr.buffer.write(proc.stderr)
        sys.exit(f"Unexpected ast-grep no-match status ({fmt}, exit {proc.returncode})")
    if fmt == "stream" and proc.stdout:
        sys.exit("Expected an empty ast-grep stream")
    if fmt == "compact":
        try:
            matches = json.loads(proc.stdout.decode("utf-8"))
        except ValueError:
            sys.exit("Missing or invalid ast-grep compact JSON")
        if matches != []:
            sys.exit("Expected an empty ast-grep JSON array")
    (out / ("astgrep-run-nomatch." + suffix)).write_bytes(proc.stdout)
PYTHON

# --- semgrep: taint rule, SARIF and native JSON ----------------------------------------------
SEMGREP_FLAGS=(--config rules/pii-taint.yml --metrics=off --disable-version-check --quiet --no-git-ignore --dataflow-traces)
semgrep scan "${SEMGREP_FLAGS[@]}" --sarif app > "$OUT/semgrep.sarif"
semgrep scan "${SEMGREP_FLAGS[@]}" --json app > "$OUT/semgrep.json"
# Stage on the destination filesystem. Restore prior files if a replacement fails.
python3 -ISB - "$OUT" "$HERE" <<'PYTHON'
import json, os, shutil, sys, tempfile
from pathlib import Path

out, here = map(Path, sys.argv[1:])
sys.path.insert(0, str(here.parent))
from fixtures.validate_samples import OUTPUTS, decode, regular, validate

with tempfile.TemporaryDirectory(dir=here) as tmp:
    stage = Path(tmp)
    files = sorted(out.iterdir())
    if {f.name for f in files} != OUTPUTS:
        sys.exit("Unexpected fixture staging contents")
    for src in files:
        regular(src)
        shutil.copy2(src, stage / src.name)
        dest = here / src.name
        if os.path.lexists(dest):
            regular(dest)
            shutil.copy2(dest, stage / (src.name + ".old"))

    # Reject ambiguous JSON before dropping the only volatile Semgrep field.
    try:
        native = stage / "semgrep.json"
        doc = decode(native.read_text(encoding="utf-8"))
        if not isinstance(doc, dict):
            raise ValueError("Expected a Semgrep object")
        doc.pop("time", None)
        native.write_text(json.dumps(doc, separators=(",", ":"), allow_nan=False) + "\n", encoding="utf-8")
        validate(stage, here / "sample", out.parent)
    except (OSError, KeyError, ValueError, TypeError, IndexError, AttributeError, RuntimeError) as exc:
        sys.exit(f"Staged synthetic checks failed: {exc}")

    # Check the staged captures with the SDK's existing expectations. Do not
    # run TestFixtureRegeneration here: that would invoke this script again.
    import unittest
    import test_siv_fixtures as checks

    checks.FIXTURES = stage
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(checks.TestSyntheticAstGrepOutput)
    result = unittest.TestResult()
    suite.run(result)
    if not result.testsRun or result.skipped or not result.wasSuccessful():
        failed = ", ".join(test.id() for test, _ in result.failures + result.errors + result.skipped)
        sys.exit(f"Staged synthetic checks failed: {failed or 'no tests ran'}")

    for src in files:
        saved = stage / (src.name + ".old")
        if saved.exists():
            shutil.copymode(saved, stage / src.name)

    changed = []
    try:
        for src in files:
            dest = here / src.name
            os.replace(stage / src.name, dest)
            changed.append(dest)
    except OSError:
        for dest in reversed(changed):
            saved = stage / (dest.name + ".old")
            if saved.exists():
                os.replace(saved, dest)
            else:
                dest.unlink()
        raise
PYTHON
echo "regenerated fixtures"
