"""Unit tests for `siv_astgrep.py` and `siv_sarif.py` SDK adapters."""

from __future__ import annotations

import json
import subprocess
import unittest
from unittest.mock import patch

from siv_astgrep import find_ast_grep, parse_astgrep_json, run_pattern, run_rule_file
from siv_sarif import _norm_uri, parse_sarif, parse_semgrep_json, run_semgrep


class TestSivAstGrep(unittest.TestCase):
    def test_parse_array_and_metavars(self) -> None:
        raw = json.dumps(
            [
                {
                    "file": "/repo/app/api.py",
                    "ruleId": "http-client-call",
                    "text": "httpx.AsyncClient(timeout=8.5)",
                    "range": {
                        "start": {"line": 11, "column": 8},
                        "end": {"line": 11, "column": 38},
                    },
                    "metaVariables": {
                        "single": {"CLIENT": {"text": "AsyncClient"}},
                        "multi": {"ARGS": [{"text": "timeout=8.5"}]},
                    },
                }
            ]
        )
        matches = parse_astgrep_json(raw, project_root="/repo")
        self.assertEqual(len(matches), 1)
        m = matches[0]
        self.assertEqual(m.file, "app/api.py")
        self.assertEqual(m.line, 12)
        self.assertEqual(m.col, 8)
        self.assertEqual(m.metavars["CLIENT"], "AsyncClient")
        self.assertEqual(m.multi_metavars["ARGS"], ["timeout=8.5"])

    def test_run_commands_separate_target_path_with_double_dash(self) -> None:
        fake_res = subprocess.CompletedProcess(args=[], returncode=0, stdout="[]", stderr="")
        with patch("siv_astgrep.subprocess.run", return_value=fake_res) as mock_run:
            run_pattern("foo()", "python", "-weird.py", binary="/bin/ast-grep")
            run_rule_file("rule.yml", "-weird.py", binary="/bin/ast-grep")
        self.assertEqual(
            mock_run.call_args_list[0].args[0],
            ["/bin/ast-grep", "run", "--pattern", "foo()", "--lang", "python", "--json", "--", "-weird.py"],
        )
        self.assertEqual(
            mock_run.call_args_list[1].args[0],
            ["/bin/ast-grep", "scan", "--rule", "rule.yml", "--json", "--", "-weird.py"],
        )

    def test_find_ast_grep_probes_sg_with_timeout(self) -> None:
        def fake_which(name: str) -> str | None:
            return "/usr/bin/sg" if name == "sg" else None

        with patch.dict("os.environ", {}, clear=False), \
             patch("siv_astgrep.os.environ.get", return_value=None), \
             patch("siv_astgrep.shutil.which", side_effect=fake_which), \
             patch("siv_astgrep.subprocess.run", side_effect=subprocess.TimeoutExpired(["/usr/bin/sg", "--version"], 10)) as mock_run:
            self.assertIsNone(find_ast_grep())
        self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 10)


class TestSivSarif(unittest.TestCase):
    def test_parse_sarif_with_taint_code_flow(self) -> None:
        sarif = {
            "version": "2.1.0",
            "runs": [
                {
                    "tool": {"driver": {"name": "CodeQL"}},
                    "results": [
                        {
                            "ruleId": "py/pii-in-logs",
                            "level": "error",
                            "message": {"text": "PII reaches logger"},
                            "locations": [
                                {
                                    "physicalLocation": {
                                        "artifactLocation": {"uri": "app/users.py"},
                                        "region": {"startLine": 42, "startColumn": 12},
                                    }
                                }
                            ],
                            "codeFlows": [
                                {
                                    "threadFlows": [
                                        {
                                            "locations": [
                                                {
                                                    "location": {
                                                        "physicalLocation": {
                                                            "artifactLocation": {"uri": "app/users.py"},
                                                            "region": {"startLine": 10, "startColumn": 5},
                                                        },
                                                        "message": {"text": "user.email"},
                                                    }
                                                },
                                                {
                                                    "location": {
                                                        "physicalLocation": {
                                                            "artifactLocation": {"uri": "app/users.py"},
                                                            "region": {"startLine": 42, "startColumn": 12},
                                                        },
                                                        "message": {"text": "logger.info(...)"},
                                                    }
                                                },
                                            ]
                                        }
                                    ]
                                }
                            ],
                        }
                    ],
                }
            ],
        }
        findings = parse_sarif(sarif)
        self.assertEqual(len(findings), 1)
        f = findings[0]
        self.assertEqual(f.tool, "CodeQL")
        self.assertEqual(f.rule_id, "py/pii-in-logs")
        self.assertEqual(f.file, "app/users.py")
        self.assertEqual(f.line, 42)
        self.assertEqual(len(f.code_flow), 2)
        self.assertEqual(f.code_flow[0].line, 10)
        self.assertEqual(f.code_flow[1].line, 42)

    def test_parse_semgrep_json_with_dataflow_trace(self) -> None:
        semgrep = {
            "results": [
                {
                    "check_id": "pii.taint.log",
                    "path": "app/auth.py",
                    "start": {"line": 28, "col": 9},
                    "extra": {
                        "message": "PII flows into logger",
                        "severity": "ERROR",
                        "dataflow_trace": {
                            "taint_source": [
                                "CliLoc",
                                [{"path": "app/auth.py", "start": {"line": 14, "col": 5}}, "user.ssn"],
                            ],
                            "intermediate_vars": [
                                {
                                    "location": {"path": "app/auth.py", "start": {"line": 20, "col": 5}},
                                    "content": "msg",
                                }
                            ],
                            "taint_sink": [
                                "CliLoc",
                                [{"path": "app/auth.py", "start": {"line": 28, "col": 9}}, "panel.show(msg)"],
                            ],
                        },
                    },
                }
            ]
        }
        findings = parse_semgrep_json(semgrep)
        self.assertEqual(len(findings), 1)
        f = findings[0]
        self.assertEqual(f.tool, "semgrep")
        self.assertEqual(len(f.code_flow), 3)
        self.assertEqual(f.code_flow[0].snippet, "user.ssn")
        self.assertEqual(f.code_flow[1].message, "var:msg")
        self.assertEqual(f.code_flow[2].snippet, "panel.show(msg)")

    def test_file_uri_with_drive_in_netloc_and_unc(self) -> None:
        self.assertEqual(_norm_uri("file://C:/a.py", None), "C:/a.py")
        self.assertEqual(_norm_uri("file://c:/proj/a.py", "C:\\proj"), "a.py")
        self.assertEqual(_norm_uri("file://server/share/a.py", None), "//server/share/a.py")

    def test_parse_sarif_handles_none_locations_and_start_line(self) -> None:
        sarif = {
            "version": "2.1.0",
            "runs": [
                {
                    "tool": {"driver": {"name": "Tool"}},
                    "results": [
                        {
                            "ruleId": "r1",
                            "message": {"text": "only null loc"},
                            "locations": [None],
                            "codeFlows": [
                                {
                                    "threadFlows": [
                                        {
                                            "locations": [
                                                None,
                                                {
                                                    "location": {
                                                        "physicalLocation": {
                                                            "artifactLocation": {"uri": "a.py"},
                                                            "region": {"startLine": None, "startColumn": None},
                                                        }
                                                    }
                                                },
                                            ]
                                        }
                                    ]
                                }
                            ],
                        },
                        {
                            "ruleId": "r2",
                            "message": {"text": "null before real"},
                            "locations": [
                                None,
                                {
                                    "physicalLocation": {
                                        "artifactLocation": {"uri": "b.py"},
                                        "region": {"startLine": None, "startColumn": None},
                                    }
                                },
                            ],
                        },
                    ],
                }
            ],
        }
        findings = parse_sarif(sarif)
        by_rule = {f.rule_id: f for f in findings}
        self.assertEqual((by_rule["r1"].file, by_rule["r1"].line, by_rule["r1"].col), ("", 1, 0))
        self.assertEqual(len(by_rule["r1"].code_flow), 1)
        self.assertEqual((by_rule["r1"].code_flow[0].file, by_rule["r1"].code_flow[0].line, by_rule["r1"].code_flow[0].col), ("a.py", 1, 0))
        self.assertEqual((by_rule["r2"].file, by_rule["r2"].line, by_rule["r2"].col), ("b.py", 1, 0))

    def test_run_semgrep_uses_utf8_encoding(self) -> None:
        fake_res = subprocess.CompletedProcess(args=[], returncode=0, stdout='{"results": []}', stderr="")
        with patch("siv_sarif.subprocess.run", return_value=fake_res) as mock_run:
            self.assertEqual(run_semgrep("rules.yml", "src", binary="/bin/semgrep"), [])
        self.assertEqual(mock_run.call_args.kwargs.get("encoding"), "utf-8")


if __name__ == "__main__":
    unittest.main()
