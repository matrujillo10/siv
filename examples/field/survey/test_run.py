"""Offline controls for the survey evidence, without fetching or running a repository."""
import csv
import io
from pathlib import Path
import runpy
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import companions
import history
import run

REV = "a" * 40


def archive(names):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w:gz", pax_headers={"comment": REV}) as out:
        for name in names:
            entry = tarfile.TarInfo(name)
            if name.endswith("link.py"):
                entry.type = tarfile.SYMTYPE
                entry.linkname = "../test.py"
            else:
                entry.size = 1
            out.addfile(entry, io.BytesIO(b"x"))
    return data.getvalue()


class Evidence(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name)

    def test_count_all_regular_files_but_copy_only_selected_inputs(self):
        data = archive(["r/a.py", "r/b.rs", "r/link.py", "r/.git/test.py"])
        stats = run.select(io.BytesIO(data), self.source, REV, lambda p: p.endswith(".py"))
        self.assertEqual(stats, {"archive_files": 3, "archive_bytes": 3})
        self.assertEqual(list(run.inventory(self.source)), ["a.py"])

    def test_wrong_revision_incomplete_or_ambiguous_tree_stops(self):
        data = archive(["r/test.py"])
        for payload, revision, reason in [
            (data, "b" * 40, ValueError),
            (data[:-5], REV, EOFError),
            (archive(["r/../lost.py"]), REV, ValueError),
            (archive(["r/file", "s/file"]), REV, ValueError),
            (archive(["r/a", "r/a"]), REV, FileExistsError),
        ]:
            with self.subTest(reason=reason), self.assertRaises(reason):
                run.select(io.BytesIO(payload), self.source / reason.__name__, revision, bool)

    def test_rust_edit_preserves_encoding_and_line_endings(self):
        case = runpy.run_path(str(run.ROOT / "rust/case.py"))
        file = self.source / case["FIXTURE"]["manifest"]
        file.parent.mkdir(parents=True)
        original = b'\xef\xbb\xbf[package]\r\nname = "store"\r\n'
        file.write_bytes(original + b"[lints]\r\nworkspace = true\r\n")
        case["mutate"](case["FIXTURE"], self.source)
        self.assertEqual(file.read_bytes(), original)

    def test_unittest_stays_green_when_a_name_is_replaced(self):
        case = runpy.run_path(str(run.ROOT / "python/case.py"))
        shutil.copytree(run.ROOT / "python/fixture", self.source, dirs_exist_ok=True)
        for count in (3, 2):
            if count == 2:
                case["mutate"](case["FIXTURE"], self.source)
            result = subprocess.run([sys.executable, "-IB", "-m", "unittest", "discover"],
                                    cwd=self.source, text=True, capture_output=True, check=True)
            self.assertIn(f"Ran {count} tests", result.stderr)

    def test_every_observation_has_a_unique_pin_and_an_expected_edit(self):
        with (run.ROOT / "measurements.csv").open(newline="", encoding="utf-8") as file:
            rows = list(csv.DictReader(file))
        by_case = {(row["lane"], row["repo"]): row for row in rows}
        expected = set()
        for lane in run.LANES:
            module = runpy.run_path(str(run.ROOT / lane / "case.py"))
            for repo, case in module["PROJECTS"].items():
                expected.add((lane, repo))
                row = by_case[lane, repo]
                run.check_snapshot(row)
                with self.assertRaisesRegex(ValueError, "sha256"):
                    run.check_snapshot(dict(row, sha256="0" * 64))
                self.assertEqual(row["rule"], module["RULE"])
                self.assertEqual(row["rev"], case["rev"])
                for key in ("files", "subjects", "edited_subjects"):
                    self.assertEqual(int(row[key]), case[key])
                self.assertEqual(int(row["observed"]), len(case.get("findings", [])))
                self.assertEqual(int(row["planted"]), 1 + len(case.get("additional_hits", [])))
                self.assertRegex(row["sha256"], "^[a-f0-9]{64}$")
        self.assertEqual(len(rows), len(expected))
        self.assertEqual(set(by_case), expected)

    def test_historical_pairs_have_distinct_commits_and_measurable_results(self):
        pairs = history.PAIRS
        self.assertEqual((len(pairs), len({p["repo"] for p in pairs.values()})), (11, 10))
        # The last three checks have upstream fixes only, outside the 51 controlled edits.
        replay_lanes = (*run.LANES, "celery", "django", "etcd")
        self.assertEqual({run.load(p["lane"]).RULE for p in pairs.values()},
                         {run.load(lane).RULE for lane in replay_lanes})
        for name, case in pairs.items():
            with self.subTest(case=name):
                parent, change = case["parent"], case["change"]
                self.assertIn(case["lane"], replay_lanes)
                self.assertNotEqual(parent["rev"], change["rev"])
                self.assertNotEqual(parent["sha256"], change["sha256"])
                self.assertGreater(len(parent["findings"]), len(change["findings"]))
                for side in (parent, change):
                    self.assertRegex(side["rev"], "^[a-f0-9]{40}$")
                    self.assertRegex(side["sha256"], "^[a-f0-9]{64}$")
                    self.assertGreater(min(side[k] for k in ("files", "bytes", "subjects")), 0)
        self.assertEqual({k for k, c in pairs.items() if c["change"]["findings"]},
                         {"datafusion-20577", "evervault"})

    def test_published_history_checks_each_timing_against_the_input(self):
        with (run.ROOT / "history-times.csv").open(encoding="utf-8", newline="") as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), len(history.PAIRS) * 2 * history.TRIALS)
        text = (run.ROOT / "history.md").read_text()
        for name, case in history.PAIRS.items():
            line, = [s for s in text.splitlines() if s.startswith(f"| `{name}` |")]
            for side in ("parent", "change"):
                expected = case[side]
                batch = [r for r in rows if r["case"] == name and r["side"] == side]
                self.assertCountEqual([int(r["trial"]) for r in batch], range(1, history.TRIALS + 1))
                for row in batch:
                    self.assertRegex(row["siv"], "^[0-9a-f]{40}$")
                    self.assertEqual(row["rev"], expected["rev"])
                    self.assertEqual(int(row["files"]), expected["files"])
                    self.assertGreaterEqual(int(row["archive_files"]), expected["files"])
                    self.assertEqual(int(row["subjects"]), expected["subjects"])
                    self.assertEqual(int(row["findings"]), len(expected["findings"]))
                    for ms in ("first_ms", "repeat_ms", "uncached_ms"):
                        self.assertGreater(float(row[ms]), 0)
                self.assertIn(f'/{case["repo"]}/tree/{expected["rev"]}', line)
                times = [statistics.median(float(r[key]) for r in batch) for key in ("first_ms", "repeat_ms")]
                self.assertIn(f"| {times[0]:,.0f} / {times[1]:,.0f} |", line)

    def test_survey_timings_and_populations_are_auditable(self):
        def read(file):
            with (run.ROOT / file).open(newline="", encoding="utf-8") as stream:
                return list(csv.DictReader(stream))

        summary = read("measurements.csv")
        timing = read("trial-times.csv")
        self.assertEqual(len(timing), 3 * len(summary))
        unique = {}
        for row in summary:
            inputs = tuple(row[k] for k in ("rev", "archive_files", "archive_bytes",
                                             "files", "bytes", "sha256"))
            self.assertEqual(unique.setdefault(row["repo"], inputs), inputs)
            group = [t for t in timing if (t["lane"], t["repo"]) == (row["lane"], row["repo"])]
            self.assertEqual(sorted(t["round"] for t in group), ["1", "2", "3"])
            for key in ("cold_ms", "warm_ms", "edit_ms", "uncached_edit_ms", "restored_ms"):
                values = [float(t[key]) for t in group]
                self.assertGreater(min(values), 0)
                self.assertEqual(float(row[key]), statistics.median(values))
        self.assertEqual(len(unique), 49)
        self.assertEqual(tuple(sum(int(v[i]) for v in unique.values()) for i in range(1, 5)),
                         (470910, 4694012717, 39855, 396352974))
        self.assertTrue(all(float(t["warm_ms"]) < float(t["cold_ms"]) for t in timing))
        for r in summary:
            faster = float(r["edit_ms"]) < float(r["uncached_edit_ms"])
            self.assertEqual(faster, r["lane"] in ("go", "python"))

        # Check the recorded study, never impose these timings on the CI runner.
        controls = read("order-times.csv")
        self.assertCountEqual([c["lane"] for c in controls], list(run.LANES) * 4)
        for lane in run.LANES:
            group = [c for c in controls if c["lane"] == lane]
            repo, = {c["repo"] for c in group}
            self.assertIn(repo, run.load(lane).PROJECTS)
            self.assertEqual([c["round"] for c in group], ["1", "2", "3", "4"])
            self.assertEqual([c["first"] for c in group], ["normal", "bypass", "bypass", "normal"])
            for c in group:
                self.assertGreater(min(float(c["edit_ms"]), float(c["uncached_edit_ms"])), 0)

    def test_markdown_results_match_the_measured_rows_and_totals(self):
        with (run.ROOT / "measurements.csv").open(newline="", encoding="utf-8") as stream:
            rows = list(csv.DictReader(stream))
        sections = (run.ROOT / "results.md").read_text(encoding="utf-8").split("\n## ")
        for lane in run.LANES:
            with self.subTest(lane=lane):
                section, = [s for s in sections if s.splitlines()[0].endswith(f"]({lane}/README.md)")]
                group = [r for r in rows if r["lane"] == lane]
                subjects = sum(int(r["subjects"]) for r in group)
                findings = sum(int(r["planted"]) for r in group)
                total = (f"[{len(group)} pinned edits]({lane}/case.py) · "
                         f"{subjects:,} subjects · {findings:,} new findings")
                self.assertIn(total, section.splitlines())
                expected = []
                for row in group:
                    repo = row["repo"]
                    cells = [f"[{repo}](https://github.com/{repo}/tree/{row['rev']})",
                             f"{int(row['archive_files']):,}", f"{int(row['archive_bytes']) / 2**20:,.1f}"]
                    cells.extend(f"{int(row[k]):,}" for k in ("files", "subjects", "observed", "planted"))
                    cells.extend(f"{float(row[k]):,.0f}" for k in ("cold_ms", "warm_ms", "edit_ms"))
                    expected.append("| " + " | ".join(cells) + " |")
                self.assertEqual([line for line in section.splitlines() if line.startswith("| [")],
                                 expected)

    def test_production_summary_matches_the_recorded_controls(self):
        production = run.ROOT.parent / "production"
        with (production / "timings.csv").open(newline="", encoding="utf-8") as stream:
            observations = list(csv.DictReader(stream))
        report = (production / "measurements.md").read_text(encoding="utf-8")
        overview = (production / "README.md").read_text(encoding="utf-8")
        controls = {r["condition"]: r for r in observations if r["round"] == "bypass"}
        edits = set(controls) - {"Original input"}
        main = edits | {"Invalidate cache", "No change"}
        conditions = main | {"Restore after " + s.lower() for s in edits}
        self.assertEqual((len(observations), len(controls), len(conditions)), (35, 5, 10))
        for i in ("1", "2", "3"):
            self.assertCountEqual([r["condition"] for r in observations if r["round"] == i], conditions)
        for row in observations:
            failure = int(row["condition"] == "Tighten one rule")
            fields = ("exit_code", "pass_rules", "fail_rules", "baselined_rules",
                      "baselined_findings", "exempt_findings")
            self.assertEqual(tuple(int(row[k]) for k in fields), (failure, 209 - failure, failure, 1, 5, 107))
            if row["round"] == "bypass":
                self.assertEqual((row["extracted_scopes"], row["cached_rules"]), ("2520", "0"))
        for name in main:
            runs = [r for r in observations if r["condition"] == name and r["round"] != "bypass"]
            times = [float(r["wall_s"]) for r in runs]
            scopes, = {int(r["extracted_scopes"]) for r in runs}
            hits, = {int(r["cached_rules"]) for r in runs}
            self.assertIn(f"| {name} | {statistics.median(times):.2f} s | {hits} |", overview)
            tree, engine = (max(int(r[k]) for r in runs if r["round"] != "1") / 1024
                            for k in ("sampled_tree_peak_KiB", "sampled_siv_peak_KiB"))
            self.assertIn(f"| {name} | {statistics.median(times):.2f} | {min(times):.2f}–{max(times):.2f} | "
                          f"{scopes:,} | {hits} | {tree:,.0f} | {engine:,.0f} |", report)

    def test_bypass_first_preserves_the_cached_original(self):
        result = run.run("python", run.load("python"), None, None, bypass_first=True)
        self.assertEqual(list(result["wall_ms"]), ["cold", "warm", "uncached_edit", "edit", "restored"])

    def test_serializer_preloads_belong_to_the_view_using_them(self):
        module = run.load("django")
        project, env = run.prepare(self.source, "django", module, {})
        siv = run.certify(project, env)
        source = project / "source"
        shutil.copytree(project / "extractor/l2/fixtures/orders/input", source)
        views = source / "views.py"
        original = views.read_text()
        missing = [("source/views.py#OrderSerializer.buyer_id.buyer", 2)]
        run.check_verdict(siv("run", "--profile", code=1), "one join", module.RULE, 2, 2, missing)
        both = original.replace('select_related("seller")', 'select_related("seller", "buyer")')
        # The same serializer on two views still has two distinct read sites.
        more = both[both.index("class Orders"):].replace("class Orders", "class Archive")
        views.write_text(original + "\n" + more)
        run.check_verdict(siv("run", "--profile", code=1), "second view", module.RULE, 2, 2, missing)
        views.write_text(both + "\n" + more)
        run.check_verdict(siv("run", "--profile"), "both joined", module.RULE, 2, 2, [])
        views.write_text(both.replace('.select_related("seller", "buyer")', '.select_related("buyer")'))
        run.check_verdict(siv("run", "--profile", code=1), "getter", module.RULE, 2, 2,
                          [("source/views.py#OrderSerializer.contact.seller", 10)])
        views.write_text(original.replace('select_related("seller")', 'select_related(*paths)'))
        self.assertEqual(siv("run", code=3)["phase"], "extraction")

    def test_disruption_budget_matches_template_labels_only_in_its_namespace(self):
        module = run.load("etcd")
        project, env = run.prepare(self.source, "etcd", module, {})
        siv = run.certify(project, env)
        fixture = project / "siv/integration/correct.toml"
        (project / "source").mkdir()
        for path, content in tomllib.loads(fixture.read_text())["files"].items():
            (project / path).write_text(content)
        run.check_verdict(siv("run", "--profile"), "member", module.RULE, 3, 1, [])

        budget = project / "source/pdb.yaml"
        budget.write_text(budget.read_text().replace(
            "matchLabels: {app: store, component: db}",
            "matchExpressions: [{key: app, operator: In, values: [store]}]",
        ))
        backup = project / "source/backup.yaml"
        original = backup.read_text()
        backup.write_text(original.replace("namespace: data", "namespace: other"))
        run.check_verdict(siv("run", "--profile"), "different namespace", module.RULE, 3, 1, [])
        backup.write_text(original)
        run.check_verdict(siv("run", "--profile", code=1), "same namespace", module.RULE, 3, 1,
                          [("k8s:data/PodDisruptionBudget/db", 1)], source_file="source/pdb.yaml")

    def test_only_worker_imports_reach_tasks(self):
        case = history.PAIRS["worker"]
        module = run.load(case["lane"])
        project, env = run.prepare(self.source, case["lane"], module, case)
        siv = run.certify(project, env)
        package = project / "source/backend/app/integrations/celery/tasks"
        package.mkdir(parents=True)
        jobs = package / "orders.py"
        jobs.write_text("from celery import shared_task\n@shared_task()\ndef label(): pass\n")
        entry = package / "__init__.py"
        entry.write_text('__all__ = ["label"]\n')
        hit = (jobs.relative_to(project).as_posix() + "#label", 2)
        run.check_verdict(siv("run", "--profile", code=1), "export only", module.RULE, 2, 1, [hit])
        entry.write_text("from .orders import label\n")
        run.check_verdict(siv("run", "--profile"), "import only", module.RULE, 2, 1, [])
        jobs.unlink()
        error = siv("run", code=3)
        self.assertEqual(error["phase"], "extraction")
        self.assertIn("orders", error["message"])

    def test_history_replay_checks_the_subject_and_digest_offline(self):
        fixture = run.ROOT / "python/fixture/test_cart.py"
        module = run.load("python")
        copy = self.source / fixture.name
        shutil.copyfile(fixture, copy)
        change = run.inputs(self.source, run.inventory(self.source))
        hit = module.mutate(module.FIXTURE, self.source)
        parent = run.inputs(self.source, run.inventory(self.source))
        case = {
            "lane": "python", "repo": "local/cart", "path": fixture.name,
            "parent": dict(parent, rev=REV, subjects=3, findings=[hit]),
            "change": dict(change, rev="b" * 40, subjects=3, findings=[]),
        }

        def fetch(repo, version, include, dest, archive):
            self.assertTrue(include(fixture.name))
            self.assertFalse(include("other.py"))
            dest.mkdir()
            shutil.copyfile(copy if version["rev"] == REV else fixture, dest / fixture.name)
            return {"archive_files": 7}

        with patch.object(run, "fetch", fetch):
            self.assertEqual(history.replay(case), [("FAIL", 3, 1), ("PASS", 3, 0)])
            self.assertIn(f"[FAIL] {module.RULE}", history.terminal(case, "parent"))
            self.assertIn(f"[PASS] {module.RULE}", history.terminal(case, "change"))
            with patch.object(history, "TRIALS", 1):
                before, after = history.measure("cart", case)
                self.assertEqual(before[:8], ("cart", "parent", REV, 1, 7, 1, 3, 1))
                self.assertEqual(after[:8], ("cart", "change", "b" * 40, 1, 7, 1, 3, 0))
                self.assertGreater(min(before[8:11] + after[8:11]), 0)
            case["parent"]["findings"] = [(hit[0], hit[1] + 1)]
            with self.assertRaisesRegex(AssertionError, "findings"):
                history.replay(case)
            case["parent"]["sha256"] = "0" * 64
            with self.assertRaisesRegex(ValueError, "selected inputs"):
                history.replay(case)

    def test_reuse_two_gallery_rules_without_inheriting_project_approvals(self):
        with patch.object(run, "fetch", side_effect=AssertionError("expected local inputs")):
            companions.exercise(self.source, eui=False)


if __name__ == "__main__":
    unittest.main()
