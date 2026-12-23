"""Zero-dependency `ast-grep` (`sg`) adapter for Rung 2 polyglot `siv` extractors (ADR-012).

Allows extractors to match Tree-sitter structural patterns with metavariables
(`$NAME`, `$$$ARGS`) across 20+ languages (Python, TypeScript, Go, Rust, Java,
Kotlin, C#, Ruby, Swift, C/C++) without writing custom parsers per language.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class AstGrepMatch:
    """One ast-grep match.

    `col`/`end_col` are ast-grep's own columns: 0-based **characters (Unicode code points)**
    of the line, not bytes. `col_utf8`/`end_col_utf8` are the same positions as UTF-8 byte
    offsets (what Python's `ast` `col_offset` and SCIP UTF-8 documents use), derived from the
    `lines` text ast-grep reports; they are `None` if that text is missing.
    """

    file: str         # normalized `/` path
    line: int         # 1-based start line
    end_line: int     # 1-based end line
    col: int          # 0-based start column, in characters
    text: str
    rule_id: str = ""
    metavars: dict[str, str] = field(default_factory=dict)
    multi_metavars: dict[str, list[str]] = field(default_factory=dict)
    end_col: int = 0               # 0-based end column (exclusive), in characters
    col_utf8: int | None = None    # `col` as UTF-8 byte offset within the line
    end_col_utf8: int | None = None
    message: str = ""              # rule message (`scan --rule`), "" for `run --pattern`
    severity: str = ""             # rule severity (`scan --rule`), "" for `run --pattern`
    language: str = ""


def find_ast_grep() -> str | None:
    """Locates the `ast-grep` binary (`$SIV_AST_GREP`, `ast-grep`, or verified `sg`)."""
    override = os.environ.get("SIV_AST_GREP")
    if override and Path(override).is_file():
        return override
    for name in ("ast-grep", "sg"):
        found = shutil.which(name)
        if not found:
            continue
        if name == "sg":
            try:
                res = subprocess.run([found, "--version"], capture_output=True, text=True, timeout=10)
            except (subprocess.TimeoutExpired, OSError):
                continue
            if res.returncode != 0 or "ast-grep" not in (res.stdout + res.stderr).lower():
                continue
        return found
    return None


def _utf8_col(line_text: str | None, col: int) -> int | None:
    if line_text is None:
        return None
    return len(line_text[:col].encode("utf-8"))


def parse_astgrep_json(
    raw_json: str,
    project_root: str | Path | None = None,
    *,
    base_dir: str | Path | None = None,
) -> list[AstGrepMatch]:
    """Parses `ast-grep --json` output (`pretty`, `compact` or `stream`) into sorted `AstGrepMatch` records.

    ast-grep prints each `file` as given on its command line, i.e. relative to the directory it
    ran in: `base_dir` (default: the current directory) anchors relative paths before they are
    made relative to `project_root`. Multi-capture (`$$$ARGS`) results drop the `,` separator
    nodes ast-grep includes among the captured nodes.
    """
    text = raw_json.strip()
    if not text:
        return []

    items: list[Any] = []
    if text.startswith("["):
        parsed = json.loads(text)
        if not isinstance(parsed, list):
            raise ValueError("ast-grep JSON output is not an array")
        items.extend(parsed)
    else:
        for n, line in enumerate(text.splitlines(), 1):
            line = line.strip()
            if line:
                try:
                    items.append(json.loads(line))
                except ValueError as e:
                    raise ValueError(f"ast-grep JSON stream: line {n} is not valid JSON ({e})") from None
    for item in items:
        if not isinstance(item, dict):
            raise ValueError(f"ast-grep JSON output contains a non-object entry: {item!r}")

    root = Path(project_root).resolve() if project_root else None
    base = Path(base_dir).resolve() if base_dir else Path.cwd()
    matches: list[AstGrepMatch] = []
    for item in items:
        raw_file = str(item.get("file", ""))
        if root is not None and raw_file:
            candidate = Path(raw_file)
            if not candidate.is_absolute():
                candidate = base / candidate
            try:
                norm_file = os.path.relpath(candidate.resolve(), root).replace(os.sep, "/")
            except ValueError:
                norm_file = raw_file.replace("\\", "/")
        else:
            norm_file = raw_file.replace("\\", "/")

        rng = item.get("range", {})
        start = rng.get("start", {})
        end = rng.get("end", {})
        # ast-grep JSON uses 0-based `line` and `column` (columns count characters)
        line_1based = int(start.get("line", 0)) + 1
        end_line_1based = int(end.get("line", start.get("line", 0))) + 1
        col_0based = int(start.get("column", 0))
        end_col_0based = int(end.get("column", col_0based))

        # `lines` holds the full text of every line the match touches.
        lines_text = item.get("lines")
        text_lines = lines_text.split("\n") if isinstance(lines_text, str) else None
        first = text_lines[0] if text_lines else None
        last = text_lines[end_line_1based - line_1based] if text_lines and len(text_lines) > end_line_1based - line_1based else None

        meta = item.get("metaVariables", {}) or {}
        single_vars: dict[str, str] = {}
        for k, v in (meta.get("single", {}) or {}).items():
            if isinstance(v, dict) and "text" in v:
                single_vars[k] = str(v["text"])
        multi_vars: dict[str, list[str]] = {}
        for k, vals in (meta.get("multi", {}) or {}).items():
            if isinstance(vals, list):
                multi_vars[k] = [
                    str(v["text"])
                    for v in vals
                    if isinstance(v, dict) and "text" in v and v["text"] != ","
                ]

        matches.append(
            AstGrepMatch(
                file=norm_file,
                line=line_1based,
                end_line=end_line_1based,
                col=col_0based,
                text=str(item.get("text", "")),
                rule_id=str(item.get("ruleId", "")),
                metavars=single_vars,
                multi_metavars=multi_vars,
                end_col=end_col_0based,
                col_utf8=_utf8_col(first, col_0based),
                end_col_utf8=_utf8_col(last, end_col_0based),
                message=str(item.get("message") or ""),
                severity=str(item.get("severity") or ""),
                language=str(item.get("language") or ""),
            )
        )

    matches.sort(key=lambda m: (m.file, m.line, m.col, m.rule_id, m.text))
    return matches


def run_pattern(
    pattern: str,
    lang: str,
    target_path: str | Path,
    *,
    project_root: str | Path | None = None,
    binary: str | None = None,
) -> list[AstGrepMatch]:
    """Runs `ast-grep run --pattern <pattern> --lang <lang> --json <target_path>`.

    ast-grep reports files as given on its command line (relative to the current directory);
    they are made project-relative against `project_root`.
    """
    sg = binary or find_ast_grep()
    if not sg:
        raise RuntimeError(
            "ast-grep not found in PATH. Install with `brew install ast-grep` "
            "(or `cargo install ast-grep` / `npm i -g @ast-grep/cli`)."
        )
    cmd = [sg, "run", "--pattern", pattern, "--lang", lang, "--json", "--", str(target_path)]
    res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
    if res.returncode not in (0, 1):
        raise RuntimeError(f"ast-grep failed (rc={res.returncode}): {res.stderr.strip()}")
    return parse_astgrep_json(res.stdout, project_root=project_root)


def run_rule_file(
    rule_yaml_path: str | Path,
    target_path: str | Path,
    *,
    project_root: str | Path | None = None,
    binary: str | None = None,
) -> list[AstGrepMatch]:
    """Runs `ast-grep scan --rule <rule.yml> --json <target_path>`."""
    sg = binary or find_ast_grep()
    if not sg:
        raise RuntimeError(
            "ast-grep not found in PATH. Install with `brew install ast-grep` "
            "(or `cargo install ast-grep` / `npm i -g @ast-grep/cli`)."
        )
    cmd = [sg, "scan", "--rule", str(rule_yaml_path), "--json", "--", str(target_path)]
    res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
    if res.returncode not in (0, 1):
        raise RuntimeError(f"ast-grep scan failed (rc={res.returncode}): {res.stderr.strip()}")
    return parse_astgrep_json(res.stdout, project_root=project_root)
