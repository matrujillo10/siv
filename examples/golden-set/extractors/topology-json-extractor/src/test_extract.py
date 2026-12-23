"""Unit tests for the zero-dependency JSON topology extractor.

Run: python3 -m unittest discover -s examples/golden-set/extractors/topology-json-extractor/src -v
"""

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import extract  # noqa: E402
from siv_extractor import run_extractor  # noqa: E402


class Project:
    def __init__(self, test: unittest.TestCase):
        self.dir = tempfile.TemporaryDirectory()
        test.addCleanup(self.dir.cleanup)
        self.root = self.dir.name

    def write(self, name: str, text: str) -> str:
        path = os.path.join(self.root, name)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)
        return path

    def payload(self, files: list[str]) -> dict:
        return {
            "project_root": self.root,
            "cache_scope": "per_file",
            "options": {},
            "targets": [{"scope_key": os.path.basename(f), "path": f, "files": [f]} for f in files],
        }

    def run(self, text: str, name: str = "topology.json") -> tuple[int, list[dict], str]:
        path = self.write(name, text)
        out = io.StringIO()
        err = io.StringIO()
        code = run_extractor(
            extract.handle_file,
            stream=io.StringIO(json.dumps(self.payload([path]))),
            out=out,
            err=err,
        )
        facts = [json.loads(line) for line in out.getvalue().splitlines()] if out.getvalue() else []
        return code, facts, err.getvalue()


def entity(facts: list[dict], ent_id: str) -> dict:
    return next(f for f in facts if f.get("kind") == "entity" and f["id"] == ent_id)


def relations(facts: list[dict]) -> list[tuple[str, str, str, int]]:
    return [
        (f["name"], f["from"], f["to"], f["line"])
        for f in facts
        if f.get("kind") == "relation"
    ]


class ParsingTests(unittest.TestCase):
    def test_single_object(self) -> None:
        code, facts, err = Project(self).run(
            json.dumps(
                {
                    "kind": "Service",
                    "name": "gw",
                    "tier": "gateway",
                    "timeout_ms": 3000,
                    "fronts": "worker",
                }
            )
        )
        self.assertEqual(code, 0, err)
        self.assertEqual(facts[0], {"kind": "header", "schema_version": 1})
        gw = entity(facts, "topology:gw")
        self.assertEqual(gw["type"], "topology.Service")
        self.assertEqual(gw["attrs"], {"name": "gw", "tier": "gateway", "timeout_ms": 3000})
        self.assertEqual(gw["line"], 1)
        self.assertEqual(
            relations(facts),
            [("topology.Service.fronts", "topology:gw", "topology:worker", 1)],
        )

    def test_array_of_objects_preserves_lines(self) -> None:
        text = (
            "[\n"
            '  {"kind": "Deployment", "name": "w1", "tier": "worker", "timeout_ms": 500},\n'
            '  {"kind": "ConfigMap", "name": "ignored"},\n'
            "  {\n"
            '    "kind": "Service",\n'
            '    "metadata": {"name": "gw1"},\n'
            '    "spec": {"tier": "gateway", "timeout_ms": 2000, "fronts": ["w1", "w2"]}\n'
            "  }\n"
            "]\n"
        )
        code, facts, err = Project(self).run(text, "stack.json")
        self.assertEqual(code, 0, err)
        self.assertEqual(entity(facts, "topology:w1")["line"], 2)
        self.assertEqual(entity(facts, "topology:gw1")["line"], 4)
        self.assertEqual(
            entity(facts, "topology:gw1")["attrs"],
            {"name": "gw1", "tier": "gateway", "timeout_ms": 2000},
        )
        self.assertEqual(
            relations(facts),
            [
                ("topology.Service.fronts", "topology:gw1", "topology:w1", 4),
                ("topology.Service.fronts", "topology:gw1", "topology:w2", 4),
            ],
        )

    def test_top_level_wins_over_spec_and_metadata(self) -> None:
        code, facts, err = Project(self).run(
            json.dumps(
                {
                    "kind": "Deployment",
                    "name": "top",
                    "metadata": {"name": "nested"},
                    "timeout_ms": 5,
                    "spec": {"timeout_ms": 9},
                }
            )
        )
        self.assertEqual(code, 0, err)
        self.assertEqual(entity(facts, "topology:top")["attrs"]["timeout_ms"], 5)

    def test_empty_array_and_ignored_kinds(self) -> None:
        for text in ("[]", '{"name": "missing-kind"}', '{"kind": "ConfigMap", "name": "c"}'):
            code, facts, err = Project(self).run(text)
            self.assertEqual(code, 0, err)
            self.assertEqual(facts, [{"kind": "header", "schema_version": 1}])

    def test_non_integer_timeout_passes_through_for_host_data_quality(self) -> None:
        code, facts, err = Project(self).run(
            json.dumps({"kind": "Service", "name": "gw", "timeout_ms": "30s"})
        )
        self.assertEqual(code, 0, err)
        self.assertEqual(entity(facts, "topology:gw")["attrs"]["timeout_ms"], "30s")

    def test_null_optional_fields_are_omitted(self) -> None:
        code, facts, err = Project(self).run(
            json.dumps(
                {
                    "kind": "Service",
                    "name": "gw",
                    "tier": None,
                    "timeout_ms": None,
                    "fronts": None,
                }
            )
        )
        self.assertEqual(code, 0, err)
        self.assertEqual(entity(facts, "topology:gw")["attrs"], {"name": "gw"})
        self.assertEqual(relations(facts), [])


class FailClosedTests(unittest.TestCase):
    def assert_error(self, text: str, needle: str, line: int) -> None:
        code, facts, err = Project(self).run(text, "bad.json")
        self.assertEqual(code, 1)
        self.assertEqual(facts, [])
        self.assertIn(f"error: bad.json:{line}:", err)
        self.assertIn(needle, err)

    def test_malformed_json_and_empty_file(self) -> None:
        self.assert_error("", "empty", 1)
        self.assert_error('{"kind": "Deployment",', "JSON error", 1)
        self.assert_error('{"kind": "Deployment"}\n{"kind": "Service"}', "trailing content", 2)
        self.assert_error('[{"kind": "Deployment", "name": "a"},]', "JSON error", 1)
        self.assert_error('"just a string"', "must be an object", 1)
        self.assert_error('["not an object"]', "must be JSON objects", 1)

    def test_duplicate_keys_and_non_finite_numbers(self) -> None:
        self.assert_error('{"kind": "Deployment", "name": "a", "name": "b"}', "duplicate object key", 1)
        self.assert_error('{"kind": "Service", "name": "g", "timeout_ms": NaN}', "non-finite", 1)
        self.assert_error('{"kind": "Service", "name": "g", "timeout_ms": Infinity}', "non-finite", 1)

    def test_missing_name_and_wrong_types(self) -> None:
        self.assert_error('{"kind": "Deployment", "tier": "worker"}', "no `name`", 1)
        self.assert_error('{"kind": "Deployment", "name": ""}', "must not be empty", 1)
        self.assert_error('{"kind": "Deployment", "name": 123}', "`name` must be a string", 1)
        self.assert_error('{"kind": ["Deployment"], "name": "a"}', "`kind` must be a string", 1)
        self.assert_error('{"kind": "Service", "name": "g", "tier": [1]}', "`tier` must be a string", 1)
        self.assert_error('{"kind": "Service", "name": "g", "timeout_ms": [1]}', "`timeout_ms` must be a scalar", 1)
        self.assert_error('{"kind": "Service", "name": "g", "fronts": [1]}', "`fronts` must be a string", 1)
        self.assert_error('{"kind": "Service", "name": "g", "spec": "oops"}', "`spec` must be an object", 1)
        self.assert_error('{"kind": "Service", "metadata": []}', "`metadata` must be an object", 1)


class ProtocolTests(unittest.TestCase):
    def test_cli_only_reads_listed_files_and_emits_nothing_on_error(self) -> None:
        project = Project(self)
        good = project.write("a.json", json.dumps({"kind": "Deployment", "name": "listed"}))
        project.write("b.json", json.dumps({"kind": "Deployment", "name": "unlisted"}))
        bad = project.write("bad.json", "{broken")

        ok = subprocess.run(
            [sys.executable, os.path.join(HERE, "extract.py")],
            input=json.dumps(project.payload([good])),
            capture_output=True,
            text=True,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        lines = [json.loads(line) for line in ok.stdout.splitlines()]
        self.assertEqual([f["id"] for f in lines if f.get("kind") == "entity"], ["topology:listed"])

        fail = subprocess.run(
            [sys.executable, os.path.join(HERE, "extract.py")],
            input=json.dumps(project.payload([good, bad])),
            capture_output=True,
            text=True,
        )
        self.assertEqual(fail.returncode, 1)
        self.assertEqual(fail.stdout, "")
        self.assertIn("error: bad.json:1:", fail.stderr)


class FixtureLocationTests(unittest.TestCase):
    """Verifies committed L2 fixtures match verbatim, including `source_file` and `line`.

    `siv test-l2` intentionally compares facts semantically (ignoring `source_file` and `line`),
    so this suite catches location drift in fixtures without altering L2 semantic comparison.
    """

    def test_committed_l2_fixtures_match_source_file_and_line(self) -> None:
        pkg_root = os.path.dirname(HERE)
        for size in ("small", "medium", "large"):
            with self.subTest(fixture=size):
                fixture_dir = os.path.join(pkg_root, "l2", "fixtures", size)
                input_dir = os.path.join(fixture_dir, "input")
                expected_path = os.path.join(fixture_dir, "expected.facts.jsonl")
                files = sorted(
                    os.path.join(input_dir, name)
                    for name in os.listdir(input_dir)
                    if name.endswith(".json")
                )
                payload = {
                    "project_root": input_dir,
                    "cache_scope": "per_file",
                    "options": {},
                    "targets": [
                        {"scope_key": os.path.basename(f), "path": f, "files": [f]}
                        for f in files
                    ],
                }
                res = subprocess.run(
                    [sys.executable, "-B", os.path.join(HERE, "extract.py")],
                    input=json.dumps(payload),
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res.returncode, 0, res.stderr)
                actual = [json.loads(line) for line in res.stdout.splitlines()]
                with open(expected_path, "r", encoding="utf-8") as fh:
                    expected = [json.loads(line) for line in fh.read().splitlines()]
                self.assertEqual(actual, expected)


if __name__ == "__main__":
    unittest.main()
