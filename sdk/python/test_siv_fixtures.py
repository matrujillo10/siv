"""Exercise the SDK with synthetic documents. Regeneration tests use stand-ins."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from fixtures.project_ruff import encode, project, unique_object
from fixtures.validate_samples import OUTPUTS, QUERIES, SOURCES, ranges, validate
from siv_astgrep import parse_astgrep_json
from siv_sarif import (
    ToolReportedError,
    _norm_uri,
    parse_sarif,
    parse_semgrep_json,
)

FIXTURES = Path(__file__).resolve().parent / "fixtures"
SAMPLE = FIXTURES / "sample"
# Canonical root used by project_ruff.py for the absolute file URIs.
GEN_ROOT = "/tmp/siv-fixture-sample"


def read(name: str) -> str:
    return (FIXTURES / name).read_text(encoding="utf-8")


class TestSyntheticAstGrepOutput(unittest.TestCase):
    def parse(self, name: str, **kw):
        return parse_astgrep_json(read(name), project_root=GEN_ROOT, base_dir=GEN_ROOT, **kw)

    def test_python_stream_with_non_ascii_line(self) -> None:
        (m,) = self.parse("astgrep-run-python.stream.jsonl")
        self.assertEqual(m.file, "app/api.py")
        self.assertEqual((m.line, m.end_line), (5, 5))
        self.assertEqual(m.text, "httpx.AsyncClient(limits=budget)")
        self.assertEqual(m.multi_metavars, {"ARGS": ["limits=budget"]})
        self.assertEqual(m.language, "Python")
        self.assertEqual((m.col, m.end_col), (25, 57))
        self.assertEqual((m.col_utf8, m.end_col_utf8), (30, 62))
        line = (SAMPLE / m.file).read_text(encoding="utf-8").splitlines()[4]
        self.assertEqual(line[m.col : m.end_col], m.text)
        self.assertEqual(line.encode()[m.col_utf8 : m.end_col_utf8].decode(), m.text)

    def test_multi_metavar_drops_comma_separators(self) -> None:
        # ast-grep lists the `,` nodes between captured arguments; they are not arguments.
        raw = json.loads(read("astgrep-run-python-multiarg.compact.json"))
        self.assertIn(",", [n["text"] for n in raw[0]["metaVariables"]["multi"]["ARGS"]])
        (m,) = self.parse("astgrep-run-python-multiarg.compact.json")
        self.assertEqual(
            m.multi_metavars["ARGS"],
            ["atlas", "json=payload", "timeout=17", "stream=True"],
        )
        self.assertEqual((m.file, m.line), ("app/api.py", 12))

    def test_pretty_json_array_with_single_and_multi_metavars(self) -> None:
        (m,) = self.parse("astgrep-run-python-metavars.pretty.json")
        self.assertEqual(m.metavars, {"URL": "atlas"})
        self.assertEqual(m.multi_metavars, {"REST": ["params=sector"]})
        self.assertEqual((m.line, m.col), (11, 14))

    def test_typescript_stream(self) -> None:
        (m,) = self.parse("astgrep-run-typescript.stream.jsonl")
        self.assertEqual(m.file, "web/client.ts")
        self.assertEqual(m.language, "TypeScript")
        self.assertEqual(m.metavars, {"URL": "`/contours/${layer}.geojson`"})
        self.assertEqual(m.multi_metavars, {"REST": ['{ cache: "reload" }']})
        self.assertEqual((m.line, m.col), (2, 14))

    def test_scan_rule_carries_rule_metadata(self) -> None:
        (m,) = self.parse("astgrep-scan-rule.stream.jsonl")
        self.assertEqual(m.rule_id, "tile-preview-query")
        self.assertEqual(m.severity, "warning")
        self.assertEqual(m.message, "Tile preview uses the default wait interval")
        self.assertEqual(m.text, "requests.get(atlas, params=sector)")
        self.assertEqual(m.metavars, {"ATLAS": "atlas", "SECTOR": "sector"})

    def test_no_match_outputs(self) -> None:
        # The shared adapter also accepts streams, so check each wire format first.
        self.assertEqual((FIXTURES / "astgrep-run-nomatch.stream.jsonl").read_bytes(), b"")
        self.assertEqual(json.loads(read("astgrep-run-nomatch.compact.json")), [])
        self.assertEqual(self.parse("astgrep-run-nomatch.stream.jsonl"), [])
        self.assertEqual(self.parse("astgrep-run-nomatch.compact.json"), [])

    def test_relative_files_are_anchored_to_the_run_directory_not_the_process_cwd(self) -> None:
        # The synthetic file name is relative to the run directory. The old parser resolved it
        # against the *current* directory and produced `../../<cwd>/app/api.py` elsewhere.
        old = os.getcwd()
        os.chdir(FIXTURES)
        try:
            (m,) = parse_astgrep_json(
                read("astgrep-run-python.stream.jsonl"), project_root=GEN_ROOT, base_dir=GEN_ROOT
            )
            self.assertEqual(m.file, "app/api.py")
            # without a base_dir, relative paths are anchored at the cwd (documented default)
            (m2,) = parse_astgrep_json(read("astgrep-run-python.stream.jsonl"), project_root=FIXTURES)
            self.assertEqual(m2.file, "app/api.py")
        finally:
            os.chdir(old)

    def test_no_project_root_keeps_paths_as_printed(self) -> None:
        (m,) = parse_astgrep_json(read("astgrep-run-python.stream.jsonl"))
        self.assertEqual(m.file, json.loads(read("astgrep-run-python.stream.jsonl"))["file"])

    def test_malformed_output_is_an_error(self) -> None:
        with self.assertRaisesRegex(ValueError, "line 2 is not valid JSON"):
            parse_astgrep_json(read("astgrep-run-python.stream.jsonl").strip() + "\n{oops\n")
        with self.assertRaises(ValueError):
            parse_astgrep_json("[1, 2]")


class TestSampleConsistency(unittest.TestCase):
    def test_line_99_is_rejected_before_reading_the_match(self):
        from fixtures import validate_samples

        for name, (path, *_) in QUERIES.items():
            for edge in ("start", "end"):
                with self.subTest(name=name, edge=edge):
                    doc = json.loads(read(name))
                    item = doc[0] if isinstance(doc, list) else doc
                    item["range"][edge]["line"] = 99
                    data = (SAMPLE / path).read_bytes()
                    with patch.object(validate_samples, "parse_astgrep_json") as reader:
                        with self.assertRaises(ValueError) as error:
                            validate_samples.check_match(name, json.dumps(doc), SAMPLE, SAMPLE, data)
                        self.assertIn(name, str(error.exception))
                        reader.assert_not_called()

    def test_all_synthetic_dependencies(self):
        validate(FIXTURES, SAMPLE, SAMPLE)

    def test_optional_fields_in_reader_only(self):
        for name in QUERIES:
            doc = json.loads(read(name))
            item = doc[0] if isinstance(doc, list) else doc
            item["range"].pop("byteOffset")
            for absent in (True, False):
                if absent:
                    item.pop("lines")
                else:
                    item["lines"] = None
                match, = parse_astgrep_json(json.dumps(doc))
                self.assertEqual((match.col_utf8, match.end_col_utf8), (None, None))

    def test_unicode_messages_are_read(self):
        value = "Other diagnostic · Δ🛰"
        for name in ("ruff.sarif", "semgrep.sarif", "semgrep.json"):
            doc = json.loads(read(name))
            if name.endswith(".sarif"):
                for result in doc["runs"][0]["results"]:
                    result["message"]["text"] = value
                findings = parse_sarif(doc)
            else:
                doc["results"][0]["extra"]["message"] = value
                findings = parse_semgrep_json(doc)
            self.assertEqual([f.message for f in findings], [value] * (3 if name == "ruff.sarif" else 1))

    def test_match_ranges_in_the_five_synthetic_records(self) -> None:
        for name, path in (
            ("astgrep-run-python.stream.jsonl", "app/api.py"),
            ("astgrep-run-python-multiarg.compact.json", "app/api.py"),
            ("astgrep-run-python-metavars.pretty.json", "app/api.py"),
            ("astgrep-run-typescript.stream.jsonl", "web/client.ts"),
            ("astgrep-scan-rule.stream.jsonl", "app/api.py"),
        ):
            with self.subTest(name=name):
                data = json.loads(read(name), object_pairs_hook=unique_object)
                record = data[0] if isinstance(data, list) else data
                source = (SAMPLE / path).read_bytes()
                (match,) = parse_astgrep_json(read(name), project_root=GEN_ROOT, base_dir=GEN_ROOT)
                self.assertEqual(match.file, path)
                self.assertEqual(match.line, match.end_line)
                lines = source.splitlines(keepends=True)
                row = lines[match.line - 1].decode().rstrip("\r\n")
                self.assertIn(record["lines"], (row, row + "\n", row + "\r\n"))
                self.assertEqual(row[match.col:match.end_col], match.text)
                start = sum(map(len, lines[:match.line - 1]))
                left = start + len(row[:match.col].encode())
                right = start + len(row[:match.end_col].encode())
                self.assertEqual(record["range"]["byteOffset"], {"start": left, "end": right})
                self.assertEqual((match.col_utf8, match.end_col_utf8), (left - start, right - start))
                self.assertEqual(source[left:right].decode(), match.text)

    def _check_semgrep_source(self, sample: Path) -> None:
        path = "app/users.py"
        lines = (sample / path).read_text(encoding="utf-8").splitlines()
        (native,) = parse_semgrep_json(read("semgrep.json"))
        (sarif,) = parse_sarif(read("semgrep.sarif"))
        for finding in (native, sarif):
            self.assertEqual(finding.file, path)
            self.assertTrue(1 <= finding.line <= len(lines))
            self.assertGreaterEqual(finding.col, 1)
            self.assertEqual(lines[finding.line - 1][finding.col - 1 :], "board.paint(caption)")

    def test_semgrep_findings_point_to_sample_call(self) -> None:
        self._check_semgrep_source(SAMPLE)

    def test_missing_semgrep_source_is_detected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sample = shutil.copytree(SAMPLE, Path(tmp) / "sample")
            self._check_semgrep_source(sample)
            source = sample / "app/users.py"
            source.unlink()
            with self.assertRaises(FileNotFoundError) as caught:
                self._check_semgrep_source(sample)
            self.assertEqual(caught.exception.filename, str(source))

    def test_rule_identifiers_and_messages(self) -> None:
        (scan,) = parse_astgrep_json(read("astgrep-scan-rule.stream.jsonl"))
        (finding,) = parse_semgrep_json(read("semgrep.json"))
        for filename, key, message in (
            ("fetch-without-timeout.yml", scan.rule_id, scan.message),
            ("pii-taint.yml", finding.rule_id.removeprefix("rules."), finding.message),
        ):
            rule = (SAMPLE / "rules" / filename).read_text(encoding="utf-8")
            fields = [line.strip().removeprefix("- ") for line in rule.splitlines()]
            self.assertIn("id: " + key, fields)
            self.assertIn("message: " + message, fields)


@unittest.skipUnless(shutil.which("bash"), "fixture regeneration requires bash")
class TestFixtureRegeneration(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.fx = self.root / "fixtures"
        shutil.copytree(FIXTURES, self.fx)
        for module in ("test_siv_fixtures.py", "siv_astgrep.py", "siv_sarif.py"):
            shutil.copy2(FIXTURES.parent / module, self.root / module)
        # Make premature writes observable even when a producer returns the usual data.
        (self.fx / "ruff.sarif").write_bytes(b"previous")
        self.tool("ruff", """python3 -IB - <<'PY'
import json, os
from pathlib import Path
doc = json.loads((Path(os.environ["SAMPLES"]) / "ruff.sarif").read_bytes())
for item in doc["runs"][0]["results"]:
    item["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] = (Path.cwd() / "app/api.py").as_uri()
print(json.dumps(doc))
PY
exit 1""")
        self.tool("ast-grep", """
case "$*" in
    *nothing_matches_this*stream*) printf '%s' "$STREAM"; exit "$STREAM_RC" ;;
    *nothing_matches_this*compact*)
        printf '%s' "$DIAGNOSTIC" >&2
        printf '%s' "$COMPACT"; exit "$COMPACT_RC" ;;
    scan*) file=astgrep-scan-rule.stream.jsonl ;;
    *"--lang ts"*) file=astgrep-run-typescript.stream.jsonl ;;
    *--json=stream*) file=astgrep-run-python.stream.jsonl ;;
    *--json=compact*) file=astgrep-run-python-multiarg.compact.json ;;
    *--json=pretty*) file=astgrep-run-python-metavars.pretty.json ;;
    *) exit 2 ;;
esac
if [ "$file" = "$EMPTY_SAMPLE" ]; then exit 0; fi
cat "$SAMPLES/$file" """)
        self.tool("semgrep", """case "$*" in
    *--sarif*) cat "$SAMPLES/semgrep.sarif" ;;
    *) cat "$SAMPLES/semgrep.json" ;;
esac
exit "$SEMGREP_RC" """)

    def tool(self, name, body):
        path = self.root / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n", encoding="utf-8")
        path.chmod(0o700)

    def regenerate(self, **changes):
        env = dict(PATH=str(self.root) + os.pathsep + os.environ["PATH"], TMPDIR=str(self.root),
                   SAMPLES=str(FIXTURES), EMPTY_SAMPLE="", STREAM="", STREAM_RC="0", COMPACT="[]\n",
                   COMPACT_RC="0", DIAGNOSTIC="", SEMGREP_RC="0")
        return subprocess.run(["bash", self.fx / "regenerate.sh"], cwd=self.root,
                              env=env | changes, capture_output=True, timeout=20)

    def snapshot(self):
        return {p.name: (p.read_bytes(), p.stat().st_mode, p.stat().st_ino)
                for p in self.fx.iterdir() if p.name in OUTPUTS}

    def reject(self, **env):
        before = self.snapshot()
        result = self.regenerate(**env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"Staged synthetic checks failed", result.stderr)
        self.assertEqual(before, self.snapshot())

    def test_each_source_is_required_and_pinned(self):
        for name in SOURCES:
            path = self.fx / "sample" / name
            original = path.read_bytes()
            with self.subTest(name=name, fault="missing"):
                path.unlink()
                self.reject()
            with self.subTest(name=name, fault="modified"):
                path.write_bytes(original + b"\n")
                self.reject()
            path.write_bytes(original)

    def test_semgrep_pair_before_replace(self):
        producer = shutil.copytree(FIXTURES, self.root / "producer")
        cases = {
            "semgrep.json": ("path", "start.line", "start.col", "start.offset", "end.line",
                             "end.col", "end.offset", "extra.message", "extra.severity", "check_id"),
            "semgrep.sarif": ("uri", "startLine", "startColumn", "endLine", "endColumn"),
        }
        for name, fields in cases.items():
            for field in fields:
                with self.subTest(name=name, field=field):
                    doc = json.loads(read(name))
                    if name.endswith(".json"):
                        target = doc["results"][0]
                    else:
                        loc = doc["runs"][0]["results"][0]["locations"][0]["physicalLocation"]
                        target = loc["artifactLocation" if field == "uri" else "region"]
                    *parents, key = field.split(".")
                    for parent in parents:
                        target = target[parent]
                    target[key] = target[key] + 1 if isinstance(target[key], int) else "other"
                    (producer / name).write_text(json.dumps(doc), encoding="utf-8")
                    self.reject(SAMPLES=str(producer))
            shutil.copy2(FIXTURES / name, producer / name)
        for name in cases:
            with self.subTest(name=name, fault="duplicate"):
                raw = read(name).replace('"message":', '"message":null,"message":', 1)
                (producer / name).write_text(raw, encoding="utf-8")
                self.reject(SAMPLES=str(producer))
                shutil.copy2(FIXTURES / name, producer / name)

    def test_semgrep_status_and_shared_message(self):
        producer = shutil.copytree(FIXTURES, self.root / "producer")
        for name, updates in (
            ("semgrep.json", {"errors": [{"level": "error", "message": "failed"}]}),
            ("semgrep.json", {"skipped_rules": ["badge-on-board"]}),
            ("semgrep.sarif", {"invocations": [{"executionSuccessful": False}]}),
        ):
            doc = json.loads(read(name))
            target = doc if name.endswith(".json") else doc["runs"][0]
            target.update(updates)
            (producer / name).write_text(json.dumps(doc), encoding="utf-8")
            self.reject(SAMPLES=str(producer))
            shutil.copy2(FIXTURES / name, producer / name)
        for name in ("semgrep.json", "semgrep.sarif"):
            raw = read(name).replace("A membership number reaches the display", "Unexpected message")
            (producer / name).write_text(raw, encoding="utf-8")
        self.reject(SAMPLES=str(producer))

    def test_temporary_copy_drift(self):
        tool = self.root / "semgrep"
        base = tool.read_text(encoding="utf-8")
        for path in SOURCES:
            with self.subTest(path=path):
                tool.write_text(base.replace("set -eu", f"set -eu\necho drift >> {path}"), encoding="utf-8")
                self.reject()

    def test_each_query_before_replace(self):
        producer = shutil.copytree(FIXTURES, self.root / "producer")
        for name in QUERIES:
            doc = json.loads(read(name))
            item = doc[0] if isinstance(doc, list) else doc
            wire = json.dumps(doc)
            bad = {"duplicate": wire.replace('"line":', r'"l\u0069ne":0,"line":', 1)}
            original = item["file"]
            for prefix in ("missing/../", "app/users.py/../../"):
                item["file"] = prefix + original
                bad[prefix] = json.dumps(doc)
            item["file"] = original + "/"
            bad["slash"] = json.dumps(doc)
            item["file"] = original
            line = item["lines"]
            item["lines"] = "!" + line[1:]
            bad["same width"] = json.dumps(doc)
            item["lines"] = item["lines"][1:]
            bad["short"] = json.dumps(doc)
            item["lines"] = line
            item["range"]["end"]["column"] += 1
            bad["end"] = json.dumps(doc)
            item["range"]["end"]["column"] -= 1
            for edge in ("start", "end"):
                point = item["range"][edge]
                old = point["line"]
                point["line"] = 99
                bad[edge + " line 99"] = json.dumps(doc)
                point["line"] = old
            for key, value in (("line", True), ("column", float(item["range"]["start"]["column"]))):
                old = item["range"]["start"][key]
                item["range"]["start"][key] = value
                bad[key] = json.dumps(doc)
                item["range"]["start"][key] = old
            list(ranges(item))[1]["range"]["byteOffset"]["start"] += 1
            bad["inner offset"] = json.dumps(doc)
            for label, raw in bad.items():
                with self.subTest(name=name, fault=label):
                    (producer / name).write_text(raw, encoding="utf-8")
                    self.reject(SAMPLES=str(producer))
            shutil.copy2(FIXTURES / name, producer / name)

    def test_equivalent_paths_and_spacing(self):
        producer = shutil.copytree(FIXTURES, self.root / "producer")
        for name in QUERIES:
            doc = json.loads(read(name))
            item = doc[0] if isinstance(doc, list) else doc
            item["file"] = "./app//../" + item["file"]
            item["lines"] += "\r\n"
            (producer / name).write_text(json.dumps(doc, sort_keys=True), encoding="utf-8")
        result = self.regenerate(SAMPLES=str(producer), COMPACT=" [ ]\r\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        validate(self.fx, self.fx / "sample", self.fx / "sample")

    def test_no_match_formats(self) -> None:
        for status in ("0", "1"):
            with self.subTest(status=status):
                compact = (FIXTURES / "astgrep-run-nomatch.compact.json").read_bytes().decode()
                result = self.regenerate(STREAM_RC=status, COMPACT_RC=status, COMPACT=compact)
                self.assertEqual(result.returncode, 0, result.stderr)
                for sample in FIXTURES.iterdir():
                    if sample.suffix in {".json", ".jsonl", ".sarif"}:
                        self.assertEqual((self.fx / sample.name).read_bytes(), sample.read_bytes(), sample.name)

    def test_successful_but_empty_match_output_is_not_installed(self) -> None:
        previous = {p: p.read_bytes() for p in self.fx.iterdir() if p.is_file()}
        for name in (
            "astgrep-run-python.stream.jsonl", "astgrep-run-python-multiarg.compact.json",
            "astgrep-run-python-metavars.pretty.json", "astgrep-run-typescript.stream.jsonl",
            "astgrep-scan-rule.stream.jsonl",
        ):
            with self.subTest(sample=name):
                result = self.regenerate(EMPTY_SAMPLE=name)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"Staged synthetic checks failed", result.stderr)
                self.assertEqual({p: p.read_bytes() for p in self.fx.iterdir() if p.is_file()}, previous)

    def test_failure_preserves_all_samples(self) -> None:
        def snapshot():
            return {p: (p.read_bytes(), p.stat().st_mode) for p in self.fx.rglob("*") if p.is_file()}

        previous = snapshot()
        for changes in (
            dict(COMPACT_RC="2", COMPACT=""), dict(COMPACT_RC="2"), dict(STREAM_RC="2"),
            dict(COMPACT=""), dict(COMPACT="  "), dict(COMPACT="["), dict(COMPACT="[{}]"), dict(STREAM="{}"),
            dict(COMPACT_RC="1"), dict(COMPACT_RC="1", STREAM_RC="1", DIAGNOSTIC="error"),
            dict(DIAGNOSTIC="error"), dict(SEMGREP_RC="2"),
        ):
            with self.subTest(changes=changes):
                result = self.regenerate(**changes)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(snapshot(), previous)
                self.assertFalse(list(self.root.glob("siv-fixture.*")))


class TestRuffProjection(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = json.loads(read("ruff.sarif"), object_pairs_hook=unique_object)
        self.run = self.doc["runs"][0]
        self.driver = self.run["tool"]["driver"]
        self.results = self.run["results"]

    def test_allowlist_and_normalization_preserve_bytes_and_findings(self) -> None:
        root = Path(GEN_ROOT) / "nested path"
        for rule in self.driver["rules"]:
            for key in ("help", "fullDescription", "shortDescription", "properties"):
                rule[key] = {"text": "synthetic"}
        for result in self.results:
            result["fixes"] = [{"description": {"text": "synthetic"}}]
            artifact = result["locations"][0]["physicalLocation"]["artifactLocation"]
            artifact["uri"] = (root / "app/api.py").as_uri()
        before = parse_sarif(self.doc, project_root=root)
        clean = project(self.doc, root)
        self.assertEqual(encode(clean), (FIXTURES / "ruff.sarif").read_bytes())
        self.assertEqual(parse_sarif(clean, project_root=GEN_ROOT), before)
        self.assertEqual(project(clean, Path(GEN_ROOT)), clean)

    def test_duplicate_json_key(self) -> None:
        with self.assertRaises(ValueError):
            json.loads('{"id":"F401","id":"F401"}', object_pairs_hook=unique_object)

    def test_duplicate_rule_and_duplicate_result(self) -> None:
        for items in (self.driver["rules"], self.results):
            with self.subTest(count=len(items)):
                items.append(items[0])
                with self.assertRaises(ValueError):
                    project(self.doc, Path(GEN_ROOT))
                items.pop()
                original = items[-1]
                items[-1] = items[0]
                with self.assertRaises(ValueError):
                    project(self.doc, Path(GEN_ROOT))
                items[-1] = original

    def test_unexpected_missing_or_empty_results(self) -> None:
        for results in ([], self.results[:-1], self.results + [{"ruleId": "OTHER"}],
                        [dict(self.results[0], ruleId="OTHER"), *self.results[1:]]):
            with self.subTest(count=len(results)), self.assertRaises(ValueError):
                self.run["results"] = results
                project(self.doc, Path(GEN_ROOT))

    def test_unexpected_documentation(self) -> None:
        result = self.results[0]
        physical = result["locations"][0]["physicalLocation"]
        for obj, key in (
            (self.doc, "properties"), (self.run, "description"), (self.driver, "fullDescription"),
            (self.driver["rules"][0], "messageStrings"),
            (self.driver["rules"][0]["defaultConfiguration"], "properties"),
            (result, "help"), (result["message"], "markdown"),
            (physical["region"], "snippet"), (physical["artifactLocation"], "description"),
        ):
            with self.subTest(field=key):
                obj[key] = {"text": "synthetic"}
                with self.assertRaises(ValueError):
                    project(self.doc, Path(GEN_ROOT))
                del obj[key]

    def test_drift_in_allowed_fields(self) -> None:
        result = self.results[0]
        physical = result["locations"][0]["physicalLocation"]
        for obj, key, value in (
            (self.driver, "version", "0.0.0"), (self.driver["rules"][0], "helpUri", "other"),
            (result, "level", "warning"), (result["message"], "text", "other"),
            (physical["region"], "startLine", 999), (physical["artifactLocation"], "uri", "other"),
            (result, "locations", []), (result, "locations", result["locations"] * 2),
        ):
            with self.subTest(field=key):
                original = obj[key]
                obj[key] = value
                with self.assertRaises(ValueError):
                    project(self.doc, Path(GEN_ROOT))
                obj[key] = original


class TestSyntheticRuffSarif(unittest.TestCase):
    def test_ruff_projection(self) -> None:
        run, = json.loads(read("ruff.sarif"))["runs"]
        rules = run["tool"]["driver"]["rules"]
        self.assertEqual({r["id"] for r in rules}, {"F401", "F841", "E702"})
        for rule in rules:
            self.assertEqual(set(rule), {"id", "defaultConfiguration", "helpUri"})
        self.assertTrue(all("fixes" not in r for r in run["results"]))

    def test_findings_with_project_root(self) -> None:
        findings = parse_sarif(read("ruff.sarif"), project_root=GEN_ROOT)
        self.assertEqual(
            [(f.rule_id, f.file, f.line, f.col, f.level) for f in findings],
            [
                ("F401", "app/api.py", 1, 8, "error"),
                ("E702", "app/api.py", 5, 17, "error"),
                ("F841", "app/api.py", 10, 5, "error"),
            ],
        )
        self.assertEqual({f.tool for f in findings}, {"ruff"})
        self.assertEqual([f.message for f in findings], [
            "The tile module skips this dependency",
            "Split the badge and pool assignments",
            "The estimate has no consumer",
        ])

    def test_ruff_columns_are_one_based_code_points(self) -> None:
        line = (SAMPLE / "app/api.py").read_text(encoding="utf-8").splitlines()[4]
        e702 = next(f for f in parse_sarif(read("ruff.sarif"), project_root=GEN_ROOT) if f.rule_id == "E702")
        self.assertEqual(line[e702.col - 1], ";")
        self.assertNotEqual(line.encode()[e702.col - 1 : e702.col], b";")  # not a byte offset

    def test_absolute_file_uris_are_not_mangled_without_project_root(self) -> None:
        # the old `lstrip("./")` turned `/tmp/siv-fixture-sample/app/api.py` into the
        # bogus relative path `tmp/siv-fixture-sample/app/api.py`
        files = {f.file for f in parse_sarif(read("ruff.sarif"))}
        self.assertEqual(files, {f"{GEN_ROOT}/app/api.py"})

    def test_file_outside_project_root_stays_absolute(self) -> None:
        files = {f.file for f in parse_sarif(read("ruff.sarif"), project_root="/somewhere/else")}
        self.assertEqual(files, {f"{GEN_ROOT}/app/api.py"})


class TestSyntheticSemgrepOutput(unittest.TestCase):
    def test_sarif_result_level_comes_from_the_rule_default(self) -> None:
        doc = json.loads(read("semgrep.sarif"))
        self.assertNotIn("level", doc["runs"][0]["results"][0])
        (f,) = parse_sarif(doc)
        self.assertEqual(f.tool, "Semgrep OSS")
        self.assertEqual(f.rule_id, "rules.badge-on-board")
        self.assertEqual((f.file, f.line, f.col), ("app/users.py", 4, 5))
        self.assertEqual(f.message, "A membership number reaches the display")
        self.assertEqual(f.level, "error")  # the old parser reported "warning"

    def test_json_result(self) -> None:
        (f,) = parse_semgrep_json(read("semgrep.json"))
        self.assertEqual(f.tool, "semgrep")
        self.assertEqual(f.rule_id, "rules.badge-on-board")
        self.assertEqual((f.file, f.line, f.col), ("app/users.py", 4, 5))
        self.assertEqual(f.level, "error")
        self.assertEqual(f.code_flow, [])

    def test_sarif_and_json_agree(self) -> None:
        a = parse_sarif(read("semgrep.sarif"))[0]
        b = parse_semgrep_json(read("semgrep.json"))[0]
        self.assertEqual((a.rule_id, a.file, a.line, a.col, a.message, a.level), (b.rule_id, b.file, b.line, b.col, b.message, b.level))


class TestUriNormalization(unittest.TestCase):
    def test_cases(self) -> None:
        cases = [
            ("file:///tmp/p/app/a.py", "/tmp/p", "app/a.py"),
            ("file:///tmp/p/app/a%20b.py", "/tmp/p", "app/a b.py"),
            ("file:///C:/proj/x.py", "C:\\proj", "x.py"),
            ("file:///c:/proj/sub/x.py", "C:/proj", "sub/x.py"),
            ("file:///C:/proj/x.py", None, "C:/proj/x.py"),
            ("file:///tmp/p", "/tmp/p", "."),
            ("file:///tmp/pp/x.py", "/tmp/p", "/tmp/pp/x.py"),  # sibling dir is not inside root
            (".github/workflows/ci.yml", None, ".github/workflows/ci.yml"),  # dot is part of the name
            ("./a/./b.py", None, "a/b.py"),
            ("././a.py", None, "a.py"),
            ("app\\a.py", None, "app/a.py"),
            ("a%20b/c.py", None, "a b/c.py"),
            ("a%2520b.py", None, "a%20b.py"),
            ("../x.py", None, "../x.py"),
            ("", None, ""),
        ]
        for uri, root, expected in cases:
            with self.subTest(uri=uri, root=root):
                self.assertEqual(_norm_uri(uri, root), expected)

    def test_filesystem_paths_are_never_percent_decoded(self) -> None:
        # Semgrep JSON `path` is a filesystem path, not a URI: `a%20b.py` is a real file name.
        self.assertEqual(_norm_uri("app/foo%20bar.py", None, is_uri=False), "app/foo%20bar.py")
        self.assertEqual(
            _norm_uri("/tmp/p/app/foo%20bar.py", "/tmp/p", is_uri=False), "app/foo%20bar.py"
        )
        doc = {
            "results": [
                {
                    "check_id": "r",
                    "path": "app/foo%20bar.py",
                    "start": {"line": 1, "col": 1},
                    "end": {"line": 1, "col": 2},
                    "extra": {"message": "m", "severity": "ERROR", "lines": "x"},
                }
            ],
            "errors": [],
        }
        self.assertEqual(parse_semgrep_json(doc)[0].file, "app/foo%20bar.py")

    def test_relative_project_root_is_anchored_to_the_cwd(self) -> None:
        cwd = os.getcwd().replace("\\", "/")
        uri = "file://" + ("" if cwd.startswith("/") else "/") + cwd + "/app/api.py"
        self.assertEqual(_norm_uri(uri, "."), "app/api.py")
        self.assertEqual(_norm_uri(uri, Path(".")), "app/api.py")


class TestToolErrorsAndMalformedInput(unittest.TestCase):
    # Additional synthetic error cases.
    def test_sarif_reporting_a_failed_run_is_not_returned_as_complete(self) -> None:
        doc = {
            "version": "2.1.0",
            "runs": [
                {
                    "tool": {"driver": {"name": "T"}},
                    "invocations": [
                        {
                            "executionSuccessful": False,
                            "toolExecutionNotifications": [
                                {"level": "error", "message": {"text": "parse failure in a.py"}}
                            ],
                        }
                    ],
                    "results": [],
                }
            ],
        }
        with self.assertRaisesRegex(ToolReportedError, "executionSuccessful=false"):
            parse_sarif(doc)
        self.assertEqual(parse_sarif(doc, allow_tool_errors=True), [])

    def test_semgrep_errors_are_not_silently_ignored(self) -> None:
        doc = {"results": [], "errors": [{"level": "error", "path": "a.py", "message": "Syntax error"}]}
        with self.assertRaisesRegex(ToolReportedError, "a.py: Syntax error"):
            parse_semgrep_json(doc)
        self.assertEqual(parse_semgrep_json(doc, allow_tool_errors=True), [])
        warn_only = {"results": [], "errors": [{"level": "warn", "message": "slow rule"}]}
        self.assertEqual(parse_semgrep_json(warn_only), [])

    def test_not_a_sarif_or_semgrep_document(self) -> None:
        for bad in ("[]", '{"results": []}', '{"version": "2.0.0", "runs": []}'):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    parse_sarif(bad)
        for bad in ("[]", '{"runs": []}', '{"results": 1}'):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    parse_semgrep_json(bad)

    def test_level_precedence(self) -> None:
        doc = {
            "version": "2.1.0",
            "runs": [
                {
                    "tool": {"driver": {"name": "T", "rules": [{"id": "R1", "defaultConfiguration": {"level": "note"}}]}},
                    "results": [
                        {"ruleId": "R1", "message": {"text": "m"}},
                        {"ruleId": "R1", "level": "error", "message": {"text": "m2"}},
                        {"ruleId": "R2", "message": {"text": "m3"}},
                    ],
                }
            ],
        }
        levels = {f.message: f.level for f in parse_sarif(doc)}
        self.assertEqual(levels, {"m": "note", "m2": "error", "m3": "warning"})


if __name__ == "__main__":
    unittest.main()
