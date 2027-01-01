"""Unit tests for `siv_extractor.py`: payload v1 validation, `run_extractor` and fact validation."""

from __future__ import annotations

import copy
import io
import json
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

from siv_extractor import (
    ExtractionError,
    ExtractorContext,
    Payload,
    PayloadError,
    Target,
    read_payload,
    run_extractor,
    validate_fact,
)

ROOT = "/abs/project"


def make_payload(**overrides) -> dict:
    doc = {
        "project_root": ROOT,
        "cache_scope": "per_file",
        "options": {},
        "targets": [
            {
                "scope_key": "db/migrations",
                "path": f"{ROOT}/db/migrations",
                "files": [f"{ROOT}/db/migrations/001_init.sql", f"{ROOT}/db/migrations/002_add.sql"],
            }
        ],
    }
    doc.update(overrides)
    return doc


def read(doc) -> Payload:
    return read_payload(io.StringIO(doc if isinstance(doc, str) else json.dumps(doc)))


def run(handler, doc) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    text = doc if isinstance(doc, str) else json.dumps(doc)
    rc = run_extractor(handler, stream=io.StringIO(text), out=out, err=err)
    return rc, out.getvalue(), err.getvalue()


class TestReadPayload(unittest.TestCase):
    def test_valid_payload(self) -> None:
        p = read(make_payload(options={"a": {"b": [1, 2.5, True, "x"]}}, cache_scope="per_target"))
        self.assertEqual(p.project_root, ROOT)
        self.assertEqual(p.cache_scope, "per_target")
        self.assertEqual(p.options, {"a": {"b": [1, 2.5, True, "x"]}})
        self.assertEqual(len(p.targets), 1)
        t = p.targets[0]
        self.assertIsInstance(t, Target)
        self.assertEqual(t.scope_key, "db/migrations")
        self.assertEqual(t.path, f"{ROOT}/db/migrations")
        self.assertEqual(t.files, (f"{ROOT}/db/migrations/001_init.sql", f"{ROOT}/db/migrations/002_add.sql"))

    def test_reads_bytes_stream_and_ignores_unknown_top_level_keys(self) -> None:
        raw = json.dumps(make_payload(future_field=1)).encode("utf-8")
        p = read_payload(io.BytesIO(raw))
        self.assertEqual(p.project_root, ROOT)

    def test_empty_targets_is_valid(self) -> None:
        self.assertEqual(read(make_payload(targets=[])).files(), [])

    def test_windows_absolute_paths_accepted(self) -> None:
        p = read(
            make_payload(
                project_root="C:\\proj",
                targets=[{"scope_key": "a", "path": "C:\\proj\\a", "files": ["C:\\proj\\a\\x.py"]}],
            )
        )
        self.assertEqual(p.files(), ["C:\\proj\\a\\x.py"])

    def test_drive_relative_windows_paths_are_not_absolute(self) -> None:
        for bad in ("C:", "C:foo.py", "c:sub\\a.py"):
            with self.subTest(path=bad):
                self.assert_payload_error(make_payload(project_root=bad), "project_root", "absolute")
                ctx = ExtractorContext(ROOT)
                self.assertEqual(ctx.rel_path(bad), bad.replace("\\", "/"))

    def test_files_is_sorted_deduplicated_union(self) -> None:
        doc = make_payload(
            targets=[
                {"scope_key": "b", "path": f"{ROOT}/b", "files": [f"{ROOT}/b/z.py", f"{ROOT}/b/a.py"]},
                {"scope_key": "a", "path": f"{ROOT}/a", "files": [f"{ROOT}/a/m.py", f"{ROOT}/b/a.py"]},
            ]
        )
        self.assertEqual(
            read(doc).files(),
            [f"{ROOT}/a/m.py", f"{ROOT}/b/a.py", f"{ROOT}/b/z.py"],
        )

    def assert_payload_error(self, doc, *needles: str) -> None:
        with self.assertRaises(PayloadError) as cm:
            read(doc)
        for n in needles:
            self.assertIn(n, str(cm.exception))

    def test_empty_and_non_json_and_non_object(self) -> None:
        self.assert_payload_error("", "empty")
        self.assert_payload_error("   \n", "empty")
        self.assert_payload_error("{not json", "not valid JSON")
        self.assert_payload_error("[]", "JSON object", "list")
        self.assert_payload_error('"x"', "JSON object", "str")
        self.assert_payload_error("null", "JSON object", "null")
        self.assert_payload_error(json.dumps(make_payload()) + " {}", "not valid JSON")
        self.assert_payload_error('{"project_root": NaN}', "not valid JSON")

    def test_invalid_utf8_bytes(self) -> None:
        with self.assertRaises(PayloadError) as cm:
            read_payload(io.BytesIO(b"\xff\xfe{}"))
        self.assertIn("UTF-8", str(cm.exception))

    def test_missing_required_fields_are_named(self) -> None:
        for key in ("project_root", "cache_scope", "options", "targets"):
            doc = make_payload()
            del doc[key]
            with self.subTest(missing=key):
                self.assert_payload_error(doc, f"missing required field {key}")

    def test_project_root(self) -> None:
        self.assert_payload_error(make_payload(project_root=5), "project_root", "string", "int")
        self.assert_payload_error(make_payload(project_root=None), "project_root", "null")
        self.assert_payload_error(make_payload(project_root="rel/dir"), "project_root", "absolute")
        self.assert_payload_error(make_payload(project_root=""), "project_root", "absolute")

    def test_cache_scope(self) -> None:
        self.assert_payload_error(make_payload(cache_scope="per_dir"), "cache_scope", "per_file")
        self.assert_payload_error(make_payload(cache_scope=1), "cache_scope", "string")

    def test_options_must_be_object(self) -> None:
        for bad in ([], "x", 1, None, True):
            with self.subTest(options=bad):
                self.assert_payload_error(make_payload(options=bad), "options", "object")

    def test_targets_shape(self) -> None:
        self.assert_payload_error(make_payload(targets={}), "targets", "array")
        self.assert_payload_error(make_payload(targets=["x"]), "targets[0]", "object")

    def test_target_fields(self) -> None:
        good = make_payload()["targets"][0]

        def variant(**kw):
            t = copy.deepcopy(good)
            t.update(kw)
            return make_payload(targets=[t])

        def without(key):
            t = copy.deepcopy(good)
            del t[key]
            return make_payload(targets=[t])

        self.assert_payload_error(without("scope_key"), "targets[0].scope_key")
        self.assert_payload_error(without("path"), "targets[0].path")
        self.assert_payload_error(without("files"), "missing required field targets[0].files")
        self.assert_payload_error(variant(scope_key=3), "targets[0].scope_key", "string")
        self.assert_payload_error(variant(path="relative/p"), "targets[0].path", "absolute")
        self.assert_payload_error(variant(files="a.py"), "targets[0].files", "array")
        self.assert_payload_error(variant(files=None), "targets[0].files", "array")
        self.assert_payload_error(variant(files=[f"{ROOT}/a.py", 7]), "targets[0].files[1]", "string")
        self.assert_payload_error(variant(files=["rel.py"]), "targets[0].files[0]", "absolute")
        # the second target is reported with its own index
        doc = make_payload(targets=[good, dict(good, files=[5])])
        self.assert_payload_error(doc, "targets[1].files[0]")


class TestExtractorContext(unittest.TestCase):
    def test_options_default_and_from_payload(self) -> None:
        self.assertEqual(ExtractorContext(ROOT).options, {})
        payload = read(make_payload(options={"k": {"n": 1}}))
        ctx = ExtractorContext.from_payload(payload)
        self.assertEqual(ctx.project_root, ROOT)
        self.assertEqual(ctx.options, {"k": {"n": 1}})
        ctx.options["k"]["n"] = 2  # private copy: the payload is not mutated
        self.assertEqual(payload.options, {"k": {"n": 1}})

    def test_rel_path(self) -> None:
        ctx = ExtractorContext(ROOT)
        self.assertEqual(ctx.rel_path(f"{ROOT}/a/b.py"), "a/b.py")
        self.assertEqual(ctx.rel_path(f"{ROOT}//a/./b.py"), "a/b.py")
        self.assertEqual(ctx.rel_path("a/b.py"), "a/b.py")  # already relative
        self.assertEqual(ctx.rel_path("/abs/other/x.py"), "../other/x.py")
        self.assertEqual(ExtractorContext(ROOT + "/").rel_path(f"{ROOT}/a.py"), "a.py")

    def test_rel_path_windows_style(self) -> None:
        ctx = ExtractorContext("C:\\proj")
        self.assertEqual(ctx.rel_path("C:\\proj\\src\\a.py"), "src/a.py")
        self.assertEqual(ctx.rel_path("c:/proj/src/a.py"), "src/a.py")  # drive letter case-insensitive
        self.assertEqual(ctx.rel_path("src\\a.py"), "src/a.py")
        with self.assertRaises(ValueError):
            ctx.rel_path("D:\\other\\a.py")
        # Windows separators are normalized on any host, also for POSIX roots
        self.assertEqual(ExtractorContext(ROOT).rel_path("sub\\dir\\f.py"), "sub/dir/f.py")

    def test_source_file_normalization_on_emit(self) -> None:
        ctx = ExtractorContext("C:\\proj")
        ctx.entity(id="a", type="t.A", source_file="C:\\proj\\src\\a.py", line=1)
        ctx.entity(id="b", type="t.A", source_file=".\\src\\b.py", line=2)
        ctx.entity(id="c", type="t.A", source_file="src//c.py", line=3)
        ctx2 = ExtractorContext(ROOT)
        ctx2.entity(id="d", type="t.A", source_file=f"{ROOT}/x/d.py", line=1)
        ctx2.relation(name="t.r", from_id="a", to_id="b", source_file="./x\\e.py", line=1)
        out = io.StringIO()
        ctx.flush(out)
        files = [json.loads(l).get("source_file") for l in out.getvalue().splitlines()[1:]]
        self.assertEqual(files, ["src/a.py", "src/b.py", "src/c.py"])
        out2 = io.StringIO()
        ctx2.flush(out2)
        files2 = [json.loads(l)["source_file"] for l in out2.getvalue().splitlines()[1:]]
        self.assertEqual(files2, ["x/d.py", "x/e.py"])

    def test_source_file_rejected_when_empty_or_outside_root(self) -> None:
        ctx = ExtractorContext(ROOT)
        for bad in ("", "  ", ".", "../up.py", "/abs/other/x.py"):
            with self.subTest(source_file=bad):
                with self.assertRaises(ExtractionError):
                    ctx.entity(id="a", type="t.A", source_file=bad, line=1)
        with self.assertRaises(ExtractionError):
            ExtractorContext("C:\\proj").entity(id="a", type="t.A", source_file="D:\\x\\a.py", line=1)

    def test_emitted_records_do_not_alias_caller_attrs(self) -> None:
        ctx = ExtractorContext(ROOT)
        attrs = {"xs": [1]}
        ctx.entity(id="a", type="t.A", attrs=attrs, source_file="a.py", line=1)
        attrs["xs"].append(2)
        out = io.StringIO()
        ctx.flush(out)
        self.assertEqual(json.loads(out.getvalue().splitlines()[1])["attrs"], {"xs": [1]})

    def test_wire_order_breaks_ties_on_serialized_attrs_and_targets(self) -> None:
        ctx = ExtractorContext(ROOT)
        # Lines sort numerically. Only equal locations compare serialized attrs.
        for line, value in [(11, 0), (2, 2), (2, 10)]:
            ctx.entity(id="a", type="T", attrs={"n": value}, source_file="f", line=line)
        # Targets sort before locations, even when one is a list.
        for target, line in [(["x"], 1), ("z", 2), ("a", 11)]:
            ctx.relation(name="r", from_id="a", to_id=target, source_file="f", line=line)
        out = io.StringIO()
        ctx.flush(out)
        self.assertEqual(
            out.getvalue(),
            '{"kind": "header", "schema_version": 1}\n'
            '{"attrs": {"n": 10}, "id": "a", "kind": "entity", "line": 2, "source_file": "f", "type": "T"}\n'
            '{"attrs": {"n": 2}, "id": "a", "kind": "entity", "line": 2, "source_file": "f", "type": "T"}\n'
            '{"attrs": {"n": 0}, "id": "a", "kind": "entity", "line": 11, "source_file": "f", "type": "T"}\n'
            '{"from": "a", "kind": "relation", "line": 11, "name": "r", "source_file": "f", "to": "a"}\n'
            '{"from": "a", "kind": "relation", "line": 2, "name": "r", "source_file": "f", "to": "z"}\n'
            '{"from": "a", "kind": "relation", "line": 1, "name": "r", "source_file": "f", "to": ["x"]}\n',
        )

    def test_unicode_identifiers_sort_raw_but_nested_attrs_and_targets_sort_as_json(self) -> None:
        ctx = ExtractorContext(ROOT)
        for values in (["z"], ["é"], ["é", "x"]):
            for name in ("é", "z"):
                ctx.entity(id=name, type="T", attrs={"v": [values]}, source_file="f", line=1)
                ctx.relation(name="r", from_id=name, to_id=values, source_file="f", line=1)
        out = io.StringIO()
        ctx.flush(out)
        # In JSON, \u00e9 starts with a backslash (before z) and a comma sorts before ].
        expected = [(name, v) for name in ("z", "é") for v in (["é", "x"], ["é"], ["z"])]
        rows = [json.loads(line) for line in out.getvalue().splitlines()[1:]]
        self.assertEqual([(r["id"], r["attrs"]["v"][0]) for r in rows[:6]], expected)
        self.assertEqual([(r["from"], r["to"]) for r in rows[6:]], expected)
        self.assertIn(r"\u00e9", out.getvalue())

    def test_flush_retains_snapshots_and_accepts_more_records(self) -> None:
        ctx = ExtractorContext(ROOT)
        targets = ["z"]
        attrs = {"nested": [{"items": targets}]}

        def emit(path):
            ctx.entity(id="a", type="T", attrs=attrs, source_file=path, line=1)
            ctx.relation(name="r", from_id="a", to_id=targets, source_file=path, line=2)

        def flush():
            out = io.StringIO()
            ctx.flush(out)
            return out.getvalue()

        emit("./f")
        targets[0] = "a"
        first = flush()
        self.assertEqual(flush(), first)
        self.assertEqual(json.loads(first.splitlines()[2])["to"], ["z"])
        emit("f")
        targets[0] = "z"
        emit(f"{ROOT}/f")  # Same normalized facts as before the first flush.
        targets.clear()
        rows = [json.loads(line) for line in flush().splitlines()[1:]]
        self.assertEqual(len(rows), 4)
        self.assertEqual([r["attrs"]["nested"][0]["items"] for r in rows[:2]], [["a"], ["z"]])
        self.assertEqual([r["to"] for r in rows[2:]], [["a"], ["z"]])

    def test_deterministic_ordering_regardless_of_insertion(self) -> None:
        def build(order):
            ctx = ExtractorContext(ROOT)
            ents = [
                dict(id="b", type="t.A", attrs={"v": 2}, source_file="f.py", line=3),
                dict(id="a", type="t.B", attrs={}, source_file="f.py", line=1),
                dict(id="a", type="t.A", attrs={"v": 9}, source_file="g.py", line=1),
                dict(id="a", type="t.A", attrs={"v": 1}, source_file="g.py", line=1),
            ]
            rels = [
                dict(name="t.r", from_id="a", to_id=["y", "z"], source_file="f.py", line=2),
                dict(name="t.r", from_id="a", to_id="x", source_file="f.py", line=2),
                dict(name="t.q", from_id="z", to_id="x", source_file="f.py", line=1),
            ]
            for i in order:
                ctx.entity(**ents[i % len(ents)])
            for i in order[: len(rels)]:
                ctx.relation(**rels[i % len(rels)])
            out = io.StringIO()
            ctx.flush(out)
            return out.getvalue()

        a = build([0, 1, 2, 3])
        b = build([3, 2, 1, 0])
        # entity sets are equal for permutations of all four; relations use first three indexes
        a_ents = [l for l in a.splitlines() if '"entity"' in l]
        b_ents = [l for l in b.splitlines() if '"entity"' in l]
        self.assertEqual(a_ents, b_ents)
        lines = [json.loads(l) for l in a_ents]
        self.assertEqual(
            [(e["type"], e["id"], e["source_file"], e["attrs"]) for e in lines],
            [
                ("t.A", "a", "g.py", {"v": 1}),
                ("t.A", "a", "g.py", {"v": 9}),
                ("t.A", "b", "f.py", {"v": 2}),
                ("t.B", "a", "f.py", {}),
            ],
        )
        rel_a = [json.loads(l) for l in a.splitlines() if '"relation"' in l]
        self.assertEqual([r["name"] for r in rel_a], ["t.q", "t.r", "t.r"])
        self.assertEqual([r["to"] for r in rel_a], ["x", "x", ["y", "z"]])
        # header first, keys sorted, one JSON object per line, trailing newline
        self.assertEqual(a.splitlines()[0], '{"kind": "header", "schema_version": 1}')
        self.assertTrue(a.endswith("\n"))
        self.assertEqual(a_ents[0], json.dumps(json.loads(a_ents[0]), sort_keys=True))

    def test_identical_entities_and_relations_are_deduplicated(self) -> None:
        ctx = ExtractorContext(ROOT)
        ctx.entity(id="a", type="t.A", attrs={"x": 1, "y": 2}, source_file="./f.py", line=3)
        ctx.entity(id="a", type="t.A", attrs={"y": 2, "x": 1}, source_file="f.py", line=3)
        ctx.entity(id="b", type="t.A", source_file="f.py", line=4)
        ctx.emit({"kind": "entity", "id": "b", "type": "t.A", "source_file": "f.py", "line": 4})
        ctx.entity(id="a", type="t.A", attrs={"x": 1, "y": 3}, source_file="f.py", line=3)
        ctx.relation(name="t.r", from_id="a", to_id="b", source_file="./f.py", line=5)
        ctx.relation(name="t.r", from_id="a", to_id="b", source_file="f.py", line=5)
        ctx.relation(name="t.r", from_id="a", to_id=["b", "c"], source_file="f.py", line=5)
        ctx.relation(name="t.r", from_id="a", to_id=["b", "c"], source_file="f.py", line=5)
        out = io.StringIO()
        ctx.flush(out)
        recs = [json.loads(l) for l in out.getvalue().splitlines()[1:]]
        ents = [r for r in recs if r["kind"] == "entity"]
        rels = [r for r in recs if r["kind"] == "relation"]
        self.assertEqual(len(ents), 3)
        self.assertEqual(len(rels), 2)


class TestFactValidation(unittest.TestCase):
    def ent(self, **kw) -> dict:
        rec = {"kind": "entity", "id": "a", "type": "t.A", "attrs": {}, "source_file": "a.py", "line": 1}
        rec.update(kw)
        return rec

    def rel(self, **kw) -> dict:
        rec = {"kind": "relation", "name": "t.r", "from": "a", "to": "b", "source_file": "a.py", "line": 1}
        rec.update(kw)
        return rec

    def assert_invalid(self, rec, *needles: str) -> None:
        with self.assertRaises(ExtractionError) as cm:
            validate_fact(rec)
        for n in needles:
            self.assertIn(n, cm.exception.message)

    def test_valid_records(self) -> None:
        validate_fact(self.ent())
        validate_fact(self.ent(attrs={"n": 1, "f": 1.5, "b": False, "z": None, "l": [1, {"k": "v"}]}))
        validate_fact(self.rel())
        validate_fact(self.rel(to=["b", "c"]))
        rec = self.ent()
        del rec["attrs"]  # optional
        validate_fact(rec)

    def test_unknown_and_missing_fields(self) -> None:
        self.assert_invalid(self.ent(extra=1), "unknown field", "extra")
        self.assert_invalid(self.rel(attrs={}), "unknown field", "attrs")
        for key in ("id", "type", "source_file", "line"):
            rec = self.ent()
            del rec[key]
            with self.subTest(entity_missing=key):
                self.assert_invalid(rec, "missing", key)
        for key in ("name", "from", "to", "source_file", "line"):
            rec = self.rel()
            del rec[key]
            with self.subTest(relation_missing=key):
                self.assert_invalid(rec, "missing", key)
        self.assert_invalid({"kind": "header"}, "kind")
        self.assert_invalid("x", "object")

    def test_wrong_types(self) -> None:
        self.assert_invalid(self.ent(id=1), "entity.id", "string")
        self.assert_invalid(self.ent(id=""), "entity.id", "empty")
        self.assert_invalid(self.ent(type=None), "entity.type")
        self.assert_invalid(self.ent(attrs=[]), "attrs", "object")
        self.assert_invalid(self.ent(attrs={"x": object()}), "attrs.x", "JSON")
        self.assert_invalid(self.ent(attrs={"x": float("nan")}), "attrs.x", "finite")
        self.assert_invalid(self.ent(attrs={"x": {1: 2}}), "non-string key")
        self.assert_invalid(self.ent(source_file=3), "source_file")
        self.assert_invalid(self.ent(line="3"), "line", "integer")
        self.assert_invalid(self.ent(line=1.5), "line", "integer")
        self.assert_invalid(self.ent(line=True), "line", "integer")
        self.assert_invalid(self.ent(line=-1), "line", ">= 0")
        self.assert_invalid(self.rel(name=""), "relation.name")
        self.assert_invalid(self.rel(**{"from": 1}), "relation.from")
        self.assert_invalid(self.rel(to=3), "relation.to")
        self.assert_invalid(self.rel(to=[]), "relation.to", "empty")
        self.assert_invalid(self.rel(to=["a", 2]), "relation.to[1]")

    def test_error_carries_location_of_the_fact(self) -> None:
        with self.assertRaises(ExtractionError) as cm:
            validate_fact(self.ent(id=1, source_file="x/y.py", line=9))
        self.assertEqual((cm.exception.file, cm.exception.line), ("x/y.py", 9))

    def test_context_refuses_bad_facts_and_unknown_kwargs(self) -> None:
        ctx = ExtractorContext(ROOT)
        with self.assertRaises(ExtractionError):
            ctx.entity(id="", type="t.A", source_file="a.py", line=1)
        with self.assertRaises(ExtractionError):
            ctx.entity(id="a", type="t.A", attrs={"x": {1, 2}}, source_file="a.py", line=1)
        with self.assertRaises(ExtractionError):
            ctx.entity(id="a", type="t.A", source_file="a.py", line="1")  # type: ignore[arg-type]
        with self.assertRaises(ExtractionError):
            ctx.relation(name="r", from_id="a", to_id=[], source_file="a.py", line=1)
        with self.assertRaises(ExtractionError):
            ctx.emit({"kind": "entity", "id": "a", "type": "t", "source_file": "a.py", "line": 1, "bogus": 1})
        with self.assertRaises(TypeError):
            ctx.entity(id="a", type="t.A", source_file="a.py", line=1, bogus=1)  # type: ignore[call-arg]
        out = io.StringIO()
        ctx.flush(out)
        self.assertEqual(out.getvalue(), '{"kind": "header", "schema_version": 1}\n')  # nothing recorded

    def test_emit_accepts_raw_dict_and_normalizes(self) -> None:
        ctx = ExtractorContext(ROOT)
        ctx.emit(self.ent(source_file="./sub\\a.py"))
        out = io.StringIO()
        ctx.flush(out)
        self.assertEqual(json.loads(out.getvalue().splitlines()[1])["source_file"], "sub/a.py")


class TestRunExtractor(unittest.TestCase):
    def test_writes_once_after_all_files_succeed(self) -> None:
        class Sink:
            def __init__(self):
                self.writes = []

            def write(self, value):
                self.writes.append(value)

        def handler(ctx, absolute, relative):
            self.assertEqual(out.writes, [])
            ctx.entity(id=relative, type="T", source_file=relative, line=1)
            if fail and relative.endswith("002_add.sql"):
                raise ExtractionError("invalid second file")

        for fail in (True, False):
            out, err = Sink(), io.StringIO()
            rc = run_extractor(handler, io.StringIO(json.dumps(make_payload())), out, err)
            if fail:
                self.assertEqual((rc, out.writes), (1, []))
                self.assertEqual(err.getvalue(), "error: db/migrations/002_add.sql: invalid second file\n")
            else:
                self.assertEqual((rc, err.getvalue(), len(out.writes)), (0, "", 1))
                self.assertEqual(len(out.writes[0].splitlines()), 3)

    def test_dispatches_once_per_file_sorted_with_rel_paths(self) -> None:
        doc = make_payload(
            targets=[
                {"scope_key": "b", "path": f"{ROOT}/b", "files": [f"{ROOT}/b/z.py", f"{ROOT}/b/a.py"]},
                {"scope_key": "a", "path": f"{ROOT}/a", "files": [f"{ROOT}/a/m.py", f"{ROOT}/b/a.py"]},
            ]
        )
        calls: list[tuple[str, str]] = []

        def handler(ctx, abs_path, rel_path):
            calls.append((abs_path, rel_path))
            ctx.entity(id=rel_path, type="t.File", source_file=rel_path, line=1)

        rc, out, err = run(handler, doc)
        self.assertEqual(rc, 0, err)
        self.assertEqual(err, "")
        self.assertEqual(
            calls,
            [
                (f"{ROOT}/a/m.py", "a/m.py"),
                (f"{ROOT}/b/a.py", "b/a.py"),
                (f"{ROOT}/b/z.py", "b/z.py"),
            ],
        )
        lines = [json.loads(l) for l in out.splitlines()]
        self.assertEqual(lines[0], {"kind": "header", "schema_version": 1})
        self.assertEqual([l["id"] for l in lines[1:]], ["a/m.py", "b/a.py", "b/z.py"])

    def test_directory_scope_uses_files_not_a_walk(self) -> None:
        # the directory does not exist on disk: only payload files are used
        doc = make_payload(
            cache_scope="per_target",
            targets=[{"scope_key": "d", "path": f"{ROOT}/d", "files": [f"{ROOT}/d/only.sql"]}],
        )
        seen: list[str] = []
        rc, _, _ = run(lambda ctx, a, r: seen.append(r), doc)
        self.assertEqual(rc, 0)
        self.assertEqual(seen, ["d/only.sql"])

    def test_options_exposed_to_handler(self) -> None:
        doc = make_payload(options={"strict": True, "limits": {"max": 3}})
        got: dict = {}

        def handler(ctx, abs_path, rel_path):
            got.update(ctx.options)
            ctx.options["mutated"] = 1  # a handler mutating options must not leak between files

        rc, _, _ = run(handler, doc)
        self.assertEqual(rc, 0)
        self.assertEqual(got.get("limits"), {"max": 3})
        self.assertTrue(got["strict"])

    def test_no_files_emits_header_only(self) -> None:
        rc, out, err = run(lambda *a: self.fail("handler must not run"), make_payload(targets=[]))
        self.assertEqual((rc, err), (0, ""))
        self.assertEqual(out, '{"kind": "header", "schema_version": 1}\n')

    def test_output_is_deterministic_across_runs_and_file_order(self) -> None:
        def handler(ctx, abs_path, rel_path):
            ctx.entity(id=rel_path, type="t.F", attrs={"p": rel_path}, source_file=rel_path, line=1)
            ctx.relation(name="t.r", from_id=rel_path, to_id="x", source_file=rel_path, line=1)

        files = [f"{ROOT}/{n}.py" for n in "cab"]
        d1 = make_payload(targets=[{"scope_key": "s", "path": ROOT, "files": files}])
        d2 = make_payload(targets=[{"scope_key": "s", "path": ROOT, "files": files[::-1]}])
        self.assertEqual(run(handler, d1)[1], run(handler, d2)[1])

    def test_extraction_error_with_file_and_line(self) -> None:
        def handler(ctx, abs_path, rel_path):
            ctx.entity(id="partial", type="t.A", source_file=rel_path, line=1)
            raise ExtractionError("cannot parse statement", file=rel_path, line=7)

        rc, out, err = run(handler, make_payload())
        self.assertEqual(rc, 1)
        self.assertEqual(out, "")  # no partial facts, not even the header
        self.assertEqual(err, "error: db/migrations/001_init.sql:7: cannot parse statement\n")

    def test_extraction_error_defaults_to_current_file(self) -> None:
        rc, out, err = run(lambda c, a, r: (_ for _ in ()).throw(ExtractionError("bad input")), make_payload())
        self.assertEqual((rc, out), (1, ""))
        self.assertEqual(err, "error: db/migrations/001_init.sql: bad input\n")

    def test_extraction_error_with_absolute_file_is_made_relative(self) -> None:
        def handler(ctx, abs_path, rel_path):
            raise ExtractionError("oops", file=abs_path, line=3)

        rc, out, err = run(handler, make_payload())
        self.assertEqual((rc, out), (1, ""))
        self.assertEqual(err, "error: db/migrations/001_init.sql:3: oops\n")

    def test_error_message_is_single_line(self) -> None:
        def handler(ctx, abs_path, rel_path):
            raise ExtractionError("first\nsecond\r\nthird", file="a.py", line=1)

        _, _, err = run(handler, make_payload())
        self.assertEqual(err, "error: a.py:1: first second third\n")

    def test_invalid_fact_aborts_the_run(self) -> None:
        def handler(ctx, abs_path, rel_path):
            ctx.entity(id="ok", type="t.A", source_file=rel_path, line=1)
            ctx.entity(id="bad", type="t.A", attrs={"x": object()}, source_file=rel_path, line=4)

        rc, out, err = run(handler, make_payload())
        self.assertEqual((rc, out), (1, ""))
        self.assertTrue(err.startswith("error: db/migrations/001_init.sql:4: "), err)
        self.assertEqual(len(err.strip().splitlines()), 1)

    def test_payload_error(self) -> None:
        for bad in ("", "{", "[]", json.dumps(make_payload(options=[]))):
            with self.subTest(payload=bad):
                called = []
                rc, out, err = run(lambda *a: called.append(1), bad)
                self.assertEqual((rc, out, called), (1, "", []))
                self.assertTrue(err.startswith("error: invalid payload: "), err)
                self.assertEqual(len(err.strip().splitlines()), 1)

    def test_unexpected_exception_is_exit_1_no_stdout_with_traceback(self) -> None:
        def handler(ctx, abs_path, rel_path):
            ctx.entity(id="partial", type="t.A", source_file=rel_path, line=1)
            return {}["missing"]

        rc, out, err = run(handler, make_payload())
        self.assertEqual((rc, out), (1, ""))
        lines = err.splitlines()
        self.assertTrue(lines[0].startswith("error: db/migrations/001_init.sql: unexpected KeyError"), lines[0])
        self.assertIn("Traceback (most recent call last)", err)
        self.assertIn("KeyError: 'missing'", err)

    def test_system_exit_and_keyboard_interrupt_propagate(self) -> None:
        def exiting(ctx, a, r):
            raise SystemExit(3)

        with self.assertRaises(SystemExit):
            run(exiting, make_payload())

        def interrupted(ctx, a, r):
            raise KeyboardInterrupt

        with self.assertRaises(KeyboardInterrupt):
            run(interrupted, make_payload())

    def test_defaults_to_process_streams(self) -> None:
        import contextlib

        stdout, stderr = io.StringIO(), io.StringIO()
        old_stdin = sys.stdin
        sys.stdin = io.StringIO(json.dumps(make_payload()))
        try:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                rc = run_extractor(lambda c, a, r: c.entity(id=r, type="t.F", source_file=r, line=1))
        finally:
            sys.stdin = old_stdin
        self.assertEqual((rc, stderr.getvalue()), (0, ""))
        self.assertEqual(len(stdout.getvalue().splitlines()), 3)


class TestEndToEndSubprocess(unittest.TestCase):
    """Runs a real extractor process: real stdin/stdout/stderr pipes and exit codes."""

    SCRIPT = textwrap.dedent(
        """
        import sys
        sys.path.insert(0, {sdk!r})
        from siv_extractor import ExtractionError, run_extractor

        def handle(ctx, abs_path, rel_path):
            text = open(abs_path, encoding="utf-8").read()
            if "BAD" in text:
                raise ExtractionError("unsupported construct", file=rel_path, line=2)
            ctx.entity(id=rel_path, type="demo.File", attrs={{"opt": ctx.options.get("x")}},
                       source_file=rel_path, line=1)

        sys.exit(run_extractor(handle))
        """
    )

    def run_script(self, files: dict[str, str], options: dict) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            script = root / "ext.py"
            script.write_text(self.SCRIPT.format(sdk=str(Path(__file__).resolve().parent)))
            paths = []
            for name, content in files.items():
                p = root / "proj" / name
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(content)
                paths.append(str(p))
            payload = {
                "project_root": str(root / "proj"),
                "cache_scope": "per_file",
                "options": options,
                "targets": [{"scope_key": "all", "path": str(root / "proj"), "files": sorted(paths)}],
            }
            return subprocess.run(
                [sys.executable, str(script)],
                input=json.dumps(payload),
                capture_output=True,
                text=True,
                timeout=60,
            )

    def test_success(self) -> None:
        res = self.run_script({"b.txt": "ok", "a.txt": "ok"}, {"x": 5})
        self.assertEqual(res.returncode, 0, res.stderr)
        recs = [json.loads(l) for l in res.stdout.splitlines()]
        self.assertEqual([r.get("id") for r in recs[1:]], ["a.txt", "b.txt"])
        self.assertEqual(recs[1]["attrs"], {"opt": 5})

    def test_failure_has_no_stdout_and_exit_1(self) -> None:
        res = self.run_script({"a.txt": "ok", "b.txt": "BAD"}, {})
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stdout, "")
        self.assertEqual(res.stderr, "error: b.txt:2: unsupported construct\n")

    def test_garbage_stdin_exit_1(self) -> None:
        proc = subprocess.run(
            [sys.executable, "-c",
             f"import sys; sys.path.insert(0, {str(Path(__file__).resolve().parent)!r});"
             "from siv_extractor import run_extractor; sys.exit(run_extractor(lambda *a: None))"],
            input="not json",
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual((proc.returncode, proc.stdout), (1, ""))
        self.assertTrue(proc.stderr.startswith("error: invalid payload:"), proc.stderr)


if __name__ == "__main__":
    unittest.main()
