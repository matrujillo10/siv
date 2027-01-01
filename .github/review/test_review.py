import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import review

FINDING = {"title": "t", "file": "a.rs", "line": 2, "severity": "nit", "scenario": "s", "explanation": "e"}
PLAN = {"level": "high", "reasons": ["r"], "lenses": ["logic"], "architecture": True}
PRODUCT = {"verdict": "justified", "problem": "p", "evidence": [], "scope": "s", "questions": []}
META = {"number": 1, "head_sha": "abc", "floor": "low", "lines": {"a.rs": [1, 2, 3]}}


class ReviewTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(directory.name)
        Path("results").mkdir()
        Path("review-context").mkdir()
        output = mock.patch.object(review, "output")
        self.output = output.start()
        self.addCleanup(output.stop)

    def results(self, **values):
        for name, value in values.items():
            Path("results", f"{name}.json").write_text(json.dumps(value))

    def verdict(self, verdict, severity="important", name="logic-1"):
        return {"verdicts": [{"id": name, "verdict": verdict, "severity": severity, "reason": "because"}]}

    def complete(self, **values):
        self.results(**{"plan": PLAN, "logic": {"findings": [FINDING]}, "product": PRODUCT,
                        "architecture": {"assessment": "fine", "findings": []},
                        "verify": self.verdict("confirmed"), **values})

    def test_confirmed_finding_is_inline_with_the_verified_severity(self):
        self.complete()
        result, missing = review.build_review("results", META)
        self.assertEqual(missing, [])
        self.assertEqual((result["event"], result["commit_id"]), ("COMMENT", "abc"))
        self.assertEqual([(c["path"], c["line"]) for c in result["comments"]], [("a.rs", 2)])
        self.assertIn("Important", result["comments"][0]["body"])

    def test_rejected_and_duplicate_findings_are_not_posted(self):
        for verdict in ("rejected", "duplicate"):
            self.complete(verify=self.verdict(verdict))
            result, _ = review.build_review("results", META)
            self.assertEqual(result["comments"], [])
            self.assertNotIn("a.rs", result["body"])

    def test_already_posted_finding_is_counted_but_not_repeated(self):
        self.complete(verify=self.verdict("already_posted"))
        result, missing = review.build_review("results", META)
        self.assertEqual((result["comments"], missing), ([], []))
        self.assertIn("1 more were already posted", result["body"])
        self.assertNotIn("Not verified", result["body"])

    def test_previous_findings_only_include_this_review(self):
        bot, person = {"login": "github-actions[bot]"}, {"login": "someone"}
        finding = "bug\n\n<sub>logic reviewer</sub>"
        comments = [{"user": bot, "path": "a.rs", "line": None, "original_line": 4, "body": finding},
                    {"user": person, "path": "b.rs", "line": 1, "original_line": 1, "body": finding}]
        reviews = [{"user": bot, "body": review.MARKER + "\nintro\n### Findings\nloose"}, {"user": bot, "body": "other"}]
        with mock.patch.object(review, "api", side_effect=[comments, reviews]):
            text = review.previous_findings("o/r", 1)
        self.assertIn("## a.rs:4", text)
        self.assertIn("loose", text)
        for absent in ("b.rs", "intro", "other"):
            self.assertNotIn(absent, text)

    def test_finding_outside_the_diff_goes_to_the_body(self):
        self.complete(logic={"findings": [{**FINDING, "line": 99}]})
        result, _ = review.build_review("results", META)
        self.assertEqual(result["comments"], [])
        self.assertIn("`a.rs:99`", result["body"])

    def test_missing_reviewers_are_reported(self):
        self.complete()
        for name in ("product", "verify"):
            Path("results", f"{name}.json").unlink()
        result, missing = review.build_review("results", META)
        self.assertEqual(missing, ["product", "verify"])
        self.assertIn("Incomplete review", result["body"])
        self.assertIn("Not verified", result["body"])

    def test_finding_the_verifier_skipped_is_marked_unverified(self):
        self.complete(verify={"verdicts": []})
        result, _ = review.build_review("results", META)
        self.assertIn("Not verified", result["body"])

    def test_rejected_position_falls_back_to_the_body(self):
        self.complete()
        Path("review-context/meta.json").write_text(json.dumps(META))
        rejected = subprocess.CalledProcessError(1, "gh", stderr="gh: Unprocessable Entity (HTTP 422)")
        with mock.patch.object(review, "run", side_effect=[rejected, ""]) as run:
            review.publish("o/r", "results", False)
        second = json.loads(run.call_args.kwargs["stdin"])
        self.assertEqual(second["comments"], [])
        self.assertIn("`a.rs:2`", second["body"])

    def plan(self, risk, floor):
        Path("review-context/meta.json").write_text(json.dumps({"floor": floor}))
        if risk:
            self.results(risk={"level": risk, "reasons": []})
        else:
            Path("results/risk.json").unlink(missing_ok=True)
        review.plan("results")
        return json.loads(Path("results/plan.json").read_text())

    def test_plan_takes_the_higher_of_model_and_floor(self):
        self.assertEqual(self.plan("low", "high")["level"], "high")
        self.assertEqual(self.plan("high", "low")["level"], "high")
        low = self.plan("low", "low")
        self.assertEqual((low["lenses"], low["architecture"]), (review.LOW_RISK_LENSES, False))

    def test_failed_classifier_means_high_risk(self):
        self.assertEqual(self.plan(None, "low")["level"], "high")

    def test_risk_floor(self):
        self.assertEqual(review.risk_floor(["docs/overview.md", "README.md"]), "low")
        self.assertEqual(review.risk_floor(["docs/overview.md", "crates/siv-cli/src/main.rs"]), "medium")
        self.assertEqual(review.risk_floor(["crates/siv-solver/src/lib.rs"]), "high")
        self.assertEqual(review.risk_floor([".github/workflows/ci.yml"]), "high")

    def test_commentable_lines(self):
        patch = "--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -9 +9,2 @@ fn\n z\n+y\n\\ No newline"
        self.assertEqual(review.commentable_lines(patch), [1, 2, 3, 9, 10])

    def test_clean_neutralizes_text_but_not_code(self):
        self.assertEqual(review.clean("@bob <img> ![x](y) `Vec<T> @a`"),
                         "@\u200bbob &lt;img> [x](y) `Vec<T> @a`")

    def test_context_reads_a_real_diff(self):
        def git(*args):
            return subprocess.run(["git", "-C", "tree", "-c", "user.name=t", "-c", "user.email=t@t", *args],
                                  check=True, capture_output=True, text=True).stdout.strip()
        Path("tree/docs").mkdir(parents=True)
        git("init", "-q")
        old = "".join(f"{n}\n" for n in range(1, 30))
        Path("tree/old name.md").write_text(old)
        git("add", "."), git("commit", "-qm", "one")
        base = git("rev-parse", "HEAD")
        Path("tree/old name.md").unlink()
        Path("tree/docs/ñ.md").write_text(old.replace("15\n", "fifteen\n"))
        git("add", "."), git("commit", "-qm", "two, fixes #7")
        answers = {"repos/o/r/pulls/1": {"title": "T", "body": "see #1 and x/y#9", "user": {"login": "u"}},
                   "repos/o/r/pulls/1/comments?per_page=100&sort=created&direction=desc": [],
                   "repos/o/r/pulls/1/reviews?per_page=100": [],
                   "repos/o/r/issues/7": {"number": 7, "state": "open", "title": "Seven", "body": None}}
        with mock.patch.object(review, "api", side_effect=answers.__getitem__):
            review.context("o/r", 1, base, git("rev-parse", "HEAD"), "tree")
        meta = json.loads(Path("review-context/meta.json").read_text())
        self.assertEqual(meta["lines"], {"docs/ñ.md": list(range(12, 19))})
        self.assertEqual(meta["floor"], "low")
        self.assertIn("R\t1\t1\tdocs/ñ.md", Path("review-context/files.tsv").read_text())
        self.assertIn("Issue #7", Path("review-context/pr.md").read_text())

    def test_agent_arguments_are_read_only_and_survive_quoting(self):
        for name in review.AGENTS:
            review.agent(name)
            values = self.output.call_args.kwargs
            self.assertIn("--tools Read,Grep,Glob --permission-mode default", values["args"])
            schema = re.search(r"--json-schema '([^']*)'$", values["args"]).group(1)
            self.assertEqual(json.loads(schema), review.AGENTS[name][3])


if __name__ == "__main__":
    unittest.main()
