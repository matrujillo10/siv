"""Zero-dependency SARIF 2.1.0 & Semgrep JSON reader for Rungs 4–5 `siv` extractors (ADR-012).

Enables extractors requiring Control-Flow Graph (CFG) dominance or Dataflow/Taint
analysis (`source -> sink` without sanitizer) to delegate heavy analysis to
**Semgrep OSS** or **CodeQL** and normalize their outputs into deterministic `Fact IR` v1
without hand-rolling CFG or taint engines.
"""

from __future__ import annotations

import json
import os
import posixpath
import re
import shutil
import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlparse


class ToolReportedError(RuntimeError):
    """The analysis tool itself reported errors (failed run, unparsable files, broken rules).

    Its findings are then possibly incomplete, so by default parsing refuses to return them as
    if the analysis had covered everything (pass `allow_tool_errors=True` to accept them).
    """


@dataclass(frozen=True)
class FlowLocation:
    file: str       # normalized `/` relative path
    line: int       # 1-based
    col: int        # 1-based (or 0 if omitted)
    message: str = ""
    snippet: str = ""


@dataclass(frozen=True)
class SarifFinding:
    tool: str
    rule_id: str
    file: str
    line: int
    col: int
    message: str
    level: str = "warning"
    code_flow: list[FlowLocation] = field(default_factory=list)


_WINDOWS_DRIVE = re.compile(r"^[A-Za-z]:/")


def _norm_uri(uri: str, project_root: str | Path | None, *, is_uri: bool = True) -> str:
    """Normalizes a SARIF/Semgrep location URI or path to a `/`-separated project-relative path.

    `file://` URIs are decoded (percent-escapes, `file:///C:/...` drive paths, UNC hosts) and
    relative URIs are percent-decoded as RFC 3986 requires. An absolute path inside
    `project_root` becomes relative to it; one outside stays absolute (never a `..` path).
    A leading `./` is removed with `removeprefix`, so `.github/x.yml` keeps its dot.
    `is_uri=False` marks a plain filesystem path (Semgrep JSON `path`): it is never
    percent-decoded, so a file literally named `a%20b.py` keeps its name. A relative
    `project_root` is anchored to the current directory before the containment check.
    """
    clean = uri
    parsed = urlparse(clean) if ("://" in clean or clean.startswith("file:")) else None
    if parsed is not None and parsed.scheme == "file":
        path = unquote(parsed.path)
        if parsed.netloc and parsed.netloc != "localhost":
            if re.match(r"^[A-Za-z]:$", parsed.netloc):
                path = parsed.netloc + path  # file://C:/a.py -> C:/a.py
            else:
                path = "//" + parsed.netloc + path  # UNC share
        elif re.match(r"^/[A-Za-z]:", path):
            path = path[1:]  # file:///C:/proj/x.py -> C:/proj/x.py
        clean = path
    elif parsed is None and is_uri:
        clean = unquote(clean)
    clean = clean.replace("\\", "/")
    if not clean:
        return ""
    clean = posixpath.normpath(clean)
    is_abs = clean.startswith("/") or bool(_WINDOWS_DRIVE.match(clean))
    if project_root is not None and is_abs:
        root_str = str(project_root).replace("\\", "/")
        if not (root_str.startswith("/") or _WINDOWS_DRIVE.match(root_str + "/")):
            root_str = os.path.abspath(root_str).replace("\\", "/")
        root = posixpath.normpath(root_str)
        drive = bool(_WINDOWS_DRIVE.match(root + "/"))
        cmp_path, cmp_root = (clean.lower(), root.lower()) if drive else (clean, root)
        if cmp_path == cmp_root:
            return "."
        if cmp_path.startswith(cmp_root.rstrip("/") + "/"):
            return clean[len(root.rstrip("/")) + 1 :]
    while clean.startswith("./"):
        clean = clean.removeprefix("./")
    return clean


def _rule_default_levels(run: dict[str, Any]) -> dict[str, str]:
    """`rule id -> defaultConfiguration.level` from `tool.driver.rules` (SARIF 3.27.9)."""
    levels: dict[str, str] = {}
    for rule in ((run.get("tool") or {}).get("driver") or {}).get("rules") or []:
        if not isinstance(rule, dict):
            continue
        lvl = (rule.get("defaultConfiguration") or {}).get("level")
        if rule.get("id") and lvl:
            levels[str(rule["id"])] = str(lvl)
    return levels


def _sarif_tool_errors(run: dict[str, Any]) -> list[str]:
    problems: list[str] = []
    for inv in run.get("invocations") or []:
        if not isinstance(inv, dict):
            continue
        if inv.get("executionSuccessful") is False:
            problems.append("invocation reported executionSuccessful=false")
        for note in inv.get("toolExecutionNotifications") or []:
            if isinstance(note, dict) and note.get("level") == "error":
                problems.append(str(((note.get("message") or {}).get("text")) or "tool execution error"))
    return problems


def parse_sarif(
    raw: str | dict[str, Any],
    *,
    project_root: str | Path | None = None,
    allow_tool_errors: bool = False,
) -> list[SarifFinding]:
    """Parses a SARIF 2.1.0 document (Semgrep `--sarif`, CodeQL `database analyze --format=sarif-latest`,
    `ruff check --output-format sarif`).

    Raises `ValueError` for input that is not SARIF 2.1.0 and `ToolReportedError` when the run
    itself reports failure (unless `allow_tool_errors`). Columns/lines are the producer's own
    (1-based; the unit of a column is producer-defined, see `run.columnKind`).
    """
    doc = json.loads(raw) if isinstance(raw, str) else raw
    if not isinstance(doc, dict) or not isinstance(doc.get("runs"), list):
        raise ValueError("not a SARIF document: expected a JSON object with a `runs` array")
    version = doc.get("version")
    if version is not None and version != "2.1.0":
        raise ValueError(f"unsupported SARIF version {version!r} (expected 2.1.0)")
    findings: list[SarifFinding] = []

    for run in doc["runs"]:
        tool_name = str(
            ((run.get("tool") or {}).get("driver") or {}).get("name", "unknown")
        )
        default_levels = _rule_default_levels(run)
        problems = _sarif_tool_errors(run)
        if problems and not allow_tool_errors:
            raise ToolReportedError(f"{tool_name} reported errors: " + "; ".join(problems))
        for res in run.get("results", []) or []:
            rule_id = str(res.get("ruleId") or (res.get("rule") or {}).get("id") or "")
            # SARIF 3.27.10: an absent result level is the rule's defaultConfiguration.level,
            # else "warning". (Semgrep puts its ERROR/WARNING severity only on the rule.)
            level = str(res.get("level") or default_levels.get(rule_id) or "warning")
            msg = str(((res.get("message") or {}).get("text")) or "")

            locs = res.get("locations") or []
            first_loc = next((loc for loc in locs if isinstance(loc, dict)), None)
            phys = (first_loc.get("physicalLocation") if first_loc is not None else None) or {}
            art_uri = str(((phys.get("artifactLocation") or {}).get("uri")) or "")
            reg = phys.get("region") or {}
            raw_line = reg.get("startLine")
            raw_col = reg.get("startColumn")
            line = int(raw_line) if raw_line is not None else 1
            col = int(raw_col) if raw_col is not None else 0
            norm_file = _norm_uri(art_uri, project_root)

            # Extract first codeFlow threadFlow (taint source -> intermediate -> sink)
            flow_steps: list[FlowLocation] = []
            code_flows = res.get("codeFlows") or []
            if code_flows:
                thread_flows = code_flows[0].get("threadFlows") or []
                if thread_flows:
                    for tloc in thread_flows[0].get("locations") or []:
                        if not isinstance(tloc, dict):
                            continue
                        loc_obj = tloc.get("location") or {}
                        tphys = loc_obj.get("physicalLocation") or {}
                        turi = str(((tphys.get("artifactLocation") or {}).get("uri")) or "")
                        treg = tphys.get("region") or {}
                        tmsg = str(((loc_obj.get("message") or {}).get("text")) or "")
                        tsnip = str(((treg.get("snippet") or {}).get("text")) or "")
                        traw_line = treg.get("startLine")
                        traw_col = treg.get("startColumn")
                        flow_steps.append(
                            FlowLocation(
                                file=_norm_uri(turi, project_root),
                                line=int(traw_line) if traw_line is not None else 1,
                                col=int(traw_col) if traw_col is not None else 0,
                                message=tmsg,
                                snippet=tsnip,
                            )
                        )

            findings.append(
                SarifFinding(
                    tool=tool_name,
                    rule_id=rule_id,
                    file=norm_file,
                    line=line,
                    col=col,
                    message=msg,
                    level=level,
                    code_flow=flow_steps,
                )
            )

    findings.sort(key=lambda f: (f.file, f.line, f.col, f.rule_id, f.message))
    return findings


def load_sarif_file(
    path: str | Path,
    *,
    project_root: str | Path | None = None,
    allow_tool_errors: bool = False,
) -> list[SarifFinding]:
    return parse_sarif(
        Path(path).read_text(encoding="utf-8"),
        project_root=project_root,
        allow_tool_errors=allow_tool_errors,
    )


def parse_semgrep_json(
    raw: str | dict[str, Any],
    *,
    project_root: str | Path | None = None,
    allow_tool_errors: bool = False,
) -> list[SarifFinding]:
    """Parses `semgrep --json` output (including `extra.dataflow_trace` for taint rules).

    Raises `ValueError` if the input has no `results` array and `ToolReportedError` if semgrep
    reported errors of level `error` (unparsable files, invalid rules...) unless
    `allow_tool_errors`: the findings of such a run may be incomplete.
    """
    doc = json.loads(raw) if isinstance(raw, str) else raw
    if not isinstance(doc, dict) or not isinstance(doc.get("results"), list):
        raise ValueError("not a semgrep JSON document: expected a JSON object with a `results` array")
    if not allow_tool_errors:
        errs = [
            e
            for e in doc.get("errors") or []
            if isinstance(e, dict) and str(e.get("level", "error")).lower() == "error"
        ]
        if errs:
            detail = "; ".join(
                f"{(e.get('path') or '?')}: {(e.get('message') or e.get('type') or 'error')}" for e in errs
            )
            raise ToolReportedError(f"semgrep reported {len(errs)} error(s): {detail}")
    findings: list[SarifFinding] = []

    for res in doc.get("results", []) or []:
        rule_id = str(res.get("check_id", ""))
        norm_file = _norm_uri(str(res.get("path", "")), project_root, is_uri=False)
        start = res.get("start") or {}
        line = int(start.get("line", 1))
        col = int(start.get("col", 0))
        extra = res.get("extra") or {}
        msg = str(extra.get("message", ""))
        level = str(extra.get("severity", "WARNING")).lower()

        flow_steps: list[FlowLocation] = []
        trace = extra.get("dataflow_trace") or {}
        if isinstance(trace, dict):
            src = trace.get("taint_source")
            _append_semgrep_trace_node(src, "source", project_root, flow_steps)
            for iv in trace.get("intermediate_vars") or []:
                loc = (iv.get("location") if isinstance(iv, dict) else None) or {}
                if loc:
                    _append_semgrep_loc(loc, f"var:{iv.get('content', '')}", project_root, flow_steps)
            sink = trace.get("taint_sink")
            _append_semgrep_trace_node(sink, "sink", project_root, flow_steps)

        findings.append(
            SarifFinding(
                tool="semgrep",
                rule_id=rule_id,
                file=norm_file,
                line=line,
                col=col,
                message=msg,
                level=level,
                code_flow=flow_steps,
            )
        )

    findings.sort(key=lambda f: (f.file, f.line, f.col, f.rule_id, f.message))
    return findings


def _append_semgrep_trace_node(
    node: Any,
    label: str,
    project_root: str | Path | None,
    out: list[FlowLocation],
) -> None:
    # Semgrep encodes taint_source/taint_sink as `["CliLoc", [loc_dict, content]]`
    if isinstance(node, list) and len(node) >= 2 and isinstance(node[1], list) and node[1]:
        loc = node[1][0]
        snippet = str(node[1][1]) if len(node[1]) >= 2 else ""
        if isinstance(loc, dict):
            _append_semgrep_loc(loc, label, project_root, out, snippet=snippet)


def _append_semgrep_loc(
    loc: dict[str, Any],
    label: str,
    project_root: str | Path | None,
    out: list[FlowLocation],
    snippet: str = "",
) -> None:
    path = _norm_uri(str(loc.get("path", "")), project_root, is_uri=False)
    start = loc.get("start") or {}
    out.append(
        FlowLocation(
            file=path,
            line=int(start.get("line", 1)),
            col=int(start.get("col", 0)),
            message=label,
            snippet=snippet,
        )
    )


def run_semgrep(
    config_path: str | Path,
    target_path: str | Path,
    *,
    project_root: str | Path | None = None,
    binary: str | None = None,
) -> list[SarifFinding]:
    """Runs `semgrep scan --config <rule.yml> --json --quiet <target_path>`."""
    bin_path = binary or os.environ.get("SIV_SEMGREP") or shutil.which("semgrep")
    if not bin_path:
        raise RuntimeError(
            "semgrep not found in PATH. Install with `uv tool install semgrep` "
            "(or `brew install semgrep` / `pipx install semgrep`)."
        )
    cmd = [bin_path, "scan", "--config", str(config_path), "--json", "--quiet", str(target_path)]
    res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
    if res.returncode not in (0, 1):
        raise RuntimeError(f"semgrep failed (rc={res.returncode}): {res.stderr.strip()}")
    return parse_semgrep_json(res.stdout, project_root=project_root)
