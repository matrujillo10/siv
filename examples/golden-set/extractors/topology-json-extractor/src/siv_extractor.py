"""Zero-dependency Python mini-SDK for `siv` external extractors (ADR-012).

Handles the `Fact IR` v1 wire protocol so extractor authors and AI agents focus on
structural extraction rather than wire boilerplate:

- Reads and strictly validates the JSON request the host writes to `stdin`
  (*extractor stdin payload v1*: `project_root`, `cache_scope`, `options`, `targets[]`
  with `scope_key`, `path` and the exact `files` of the scope).
- Calls your handler once per file of the payload (`run_extractor`).
- Normalizes `source_file` to a path relative to `project_root` with `/` separators.
- Validates every emitted fact the way the host does (required fields and types) and,
  stricter than the host, refuses unknown fields.
- Emits `{"kind":"header","schema_version":1}` followed by deterministically sorted JSONL,
  and **only if the whole run succeeded**: on any failure nothing is written to stdout,
  one `error: ...` line goes to stderr and the exit code is 1, so the host never ingests
  partial facts as if they were complete.

Minimal extractor::

    import sys
    from siv_extractor import ExtractionError, run_extractor

    def handle_file(ctx, abs_path, rel_path):
        text = open(abs_path, encoding="utf-8").read()
        ...
        ctx.entity(id="x", type="demo.Thing", attrs={"n": 1}, source_file=rel_path, line=1)
        # input you cannot parse: never emit partial facts, fail loudly
        raise ExtractionError("unsupported syntax", file=rel_path, line=7)

    if __name__ == "__main__":
        sys.exit(run_extractor(handle_file))
"""

from __future__ import annotations

import copy
import io
import json
import re
import sys
import traceback
from dataclasses import dataclass, field
from typing import Any, Callable

FACT_IR_SCHEMA_VERSION = 1

CACHE_SCOPES = ("per_file", "per_target")

_ENTITY_REQUIRED = ("id", "type", "source_file", "line")
_ENTITY_OPTIONAL = ("attrs",)
_RELATION_REQUIRED = ("name", "from", "to", "source_file", "line")

_WINDOWS_DRIVE = re.compile(r"^([A-Za-z]):[\\/]")


class PayloadError(Exception):
    """The stdin payload is malformed or incomplete; the extractor must exit non-zero."""


class ExtractionError(Exception):
    """Raised by extractor code for input it cannot parse or facts it cannot emit faithfully.

    `file` (absolute or project-relative) and `line` (1-based) locate the problem and are
    echoed in the `error: <file>:<line>: <message>` line written to stderr.
    """

    def __init__(self, message: str, file: str | None = None, line: int | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.file = file
        self.line = line


@dataclass(frozen=True)
class Target:
    scope_key: str
    path: str
    files: tuple[str, ...]


@dataclass(frozen=True)
class Payload:
    project_root: str
    cache_scope: str
    options: dict = field(default_factory=dict)
    targets: tuple[Target, ...] = ()

    def files(self) -> list[str]:
        """Sorted, de-duplicated union of every target's files (the only files to read)."""
        seen: set[str] = set()
        for target in self.targets:
            seen.update(target.files)
        return sorted(seen)


# ── Path helpers (pure string logic: behave identically on POSIX and Windows hosts) ──


def _is_absolute(path: str) -> bool:
    return path.startswith("/") or path.startswith("\\\\") or bool(_WINDOWS_DRIVE.match(path))


def _split_path(path: str) -> tuple[str, bool, list[str]]:
    """Returns `(anchor, is_absolute, parts)` with `.`/`..` resolved lexically, `\\` read as `/`."""
    p = path.replace("\\", "/")
    anchor = ""
    absolute = False
    m = _WINDOWS_DRIVE.match(p)
    if m:
        anchor = m.group(1).lower() + ":"
        p = p[2:]
        absolute = True
    elif p.startswith("//") and not p.startswith("///"):
        # UNC `//server/share/...`: server and share form the anchor.
        segs = [s for s in p[2:].split("/") if s]
        anchor = "//" + "/".join(s.lower() for s in segs[:2])
        p = "/" + "/".join(segs[2:])
        absolute = True
    if p.startswith("/"):
        absolute = True
    parts: list[str] = []
    for seg in p.split("/"):
        if seg in ("", "."):
            continue
        if seg == "..":
            if parts and parts[-1] != "..":
                parts.pop()
            elif not absolute:
                parts.append("..")
            continue
        parts.append(seg)
    return anchor, absolute, parts


def _relative_to_root(path: str, project_root: str) -> str:
    """`path` relative to `project_root`, `/`-separated; relative inputs are taken as already
    relative to the root. Raises `ValueError` if an absolute path is on another drive/share."""
    anchor, absolute, parts = _split_path(path)
    if not absolute:
        return "/".join(parts)
    r_anchor, _r_abs, r_parts = _split_path(project_root)
    if anchor != r_anchor:
        raise ValueError(f"{path!r} is not on the same drive/share as project_root {project_root!r}")
    common = 0
    for a, b in zip(parts, r_parts):
        if a != b:
            break
        common += 1
    rel = [".."] * (len(r_parts) - common) + parts[common:]
    return "/".join(rel)


# ── Payload ──────────────────────────────────────────────────────────────────


def _type_name(value: Any) -> str:
    return type(value).__name__ if value is not None else "null"


def _reject_constant(name: str) -> Any:
    raise ValueError(f"non-finite number {name} is not valid JSON")


def read_payload(stream=None) -> Payload:
    """Reads ONE JSON object (stdin by default) and validates it strictly.

    Required: `project_root` (absolute path), `cache_scope` (`per_file`|`per_target`),
    `options` (object), `targets` (array of objects with `scope_key`, absolute `path` and
    `files`, a list of absolute path strings). Unknown top-level keys are ignored
    (forward compatibility). Raises `PayloadError` naming the offending field.
    """
    if stream is None:
        binary = getattr(sys.stdin, "buffer", None)
        raw: Any = binary.read() if binary is not None else sys.stdin.read()
    else:
        raw = stream.read()
    if isinstance(raw, (bytes, bytearray)):
        try:
            raw = bytes(raw).decode("utf-8")
        except UnicodeDecodeError as e:
            raise PayloadError(f"invalid payload: stdin is not valid UTF-8 ({e})") from None
    if not raw.strip():
        raise PayloadError("invalid payload: stdin is empty (expected one JSON object)")
    try:
        doc = json.loads(raw, parse_constant=_reject_constant)
    except ValueError as e:
        raise PayloadError(f"invalid payload: not valid JSON ({e})") from None
    if not isinstance(doc, dict):
        raise PayloadError(f"invalid payload: expected a JSON object, got {_type_name(doc)}")

    def need(obj: dict, key: str, where: str) -> Any:
        if key not in obj:
            raise PayloadError(f"invalid payload: missing required field {where}{key}")
        return obj[key]

    def need_str(obj: dict, key: str, where: str) -> str:
        val = need(obj, key, where)
        if not isinstance(val, str):
            raise PayloadError(
                f"invalid payload: {where}{key} must be a string, got {_type_name(val)}"
            )
        return val

    def need_abs(val: str, name: str) -> str:
        if not val or not _is_absolute(val):
            raise PayloadError(f"invalid payload: {name} must be an absolute path, got {val!r}")
        return val

    project_root = need_abs(need_str(doc, "project_root", ""), "project_root")

    cache_scope = need_str(doc, "cache_scope", "")
    if cache_scope not in CACHE_SCOPES:
        raise PayloadError(
            f"invalid payload: cache_scope must be one of {list(CACHE_SCOPES)}, got {cache_scope!r}"
        )

    options = need(doc, "options", "")
    if not isinstance(options, dict):
        raise PayloadError(f"invalid payload: options must be an object, got {_type_name(options)}")

    raw_targets = need(doc, "targets", "")
    if not isinstance(raw_targets, list):
        raise PayloadError(
            f"invalid payload: targets must be an array, got {_type_name(raw_targets)}"
        )
    targets: list[Target] = []
    for i, t in enumerate(raw_targets):
        where = f"targets[{i}]."
        if not isinstance(t, dict):
            raise PayloadError(f"invalid payload: targets[{i}] must be an object, got {_type_name(t)}")
        scope_key = need_str(t, "scope_key", where)
        path = need_abs(need_str(t, "path", where), f"{where}path")
        files = need(t, "files", where)
        if not isinstance(files, list):
            raise PayloadError(
                f"invalid payload: {where}files must be an array of strings, got {_type_name(files)}"
            )
        for j, f in enumerate(files):
            if not isinstance(f, str):
                raise PayloadError(
                    f"invalid payload: {where}files[{j}] must be a string, got {_type_name(f)}"
                )
            need_abs(f, f"{where}files[{j}]")
        targets.append(Target(scope_key=scope_key, path=path, files=tuple(files)))

    return Payload(
        project_root=project_root,
        cache_scope=cache_scope,
        options=options,
        targets=tuple(targets),
    )


# ── Fact validation ──────────────────────────────────────────────────────────


def _fact_error(message: str, rec: dict[str, Any]) -> ExtractionError:
    sf = rec.get("source_file")
    line = rec.get("line")
    return ExtractionError(
        message,
        file=sf if isinstance(sf, str) and sf else None,
        line=line if isinstance(line, int) and not isinstance(line, bool) else None,
    )


def _check_json_value(value: Any, where: str, rec: dict[str, Any]) -> None:
    if value is None or isinstance(value, (str, bool, int)):
        return
    if isinstance(value, float):
        if value != value or value in (float("inf"), float("-inf")):
            raise _fact_error(f"{where} is not a finite number", rec)
        return
    if isinstance(value, (list, tuple)):
        for i, v in enumerate(value):
            _check_json_value(v, f"{where}[{i}]", rec)
        return
    if isinstance(value, dict):
        for k, v in value.items():
            if not isinstance(k, str):
                raise _fact_error(f"{where} has a non-string key {k!r}", rec)
            _check_json_value(v, f"{where}.{k}", rec)
        return
    raise _fact_error(f"{where} is not JSON-serializable ({_type_name(value)})", rec)


def validate_fact(rec: Any) -> None:
    """Validates one entity/relation record; raises `ExtractionError` on any problem.

    Required fields and types follow the host (`siv_ir::fact::FactRecord`); unlike the host
    (which warns), unknown fields are refused, and `source_file` must be non-empty.
    """
    if not isinstance(rec, dict):
        raise ExtractionError(f"fact must be an object, got {_type_name(rec)}")
    kind = rec.get("kind")
    if kind == "entity":
        required, optional = _ENTITY_REQUIRED, _ENTITY_OPTIONAL
    elif kind == "relation":
        required, optional = _RELATION_REQUIRED, ()
    else:
        raise _fact_error(f"fact kind must be 'entity' or 'relation', got {kind!r}", rec)
    allowed = {"kind", *required, *optional}
    unknown = sorted(str(k) for k in rec if k not in allowed)
    if unknown:
        raise _fact_error(f"unknown field(s) {unknown} in {kind} (allowed: {sorted(allowed)})", rec)
    missing = [k for k in required if k not in rec]
    if missing:
        raise _fact_error(f"{kind} is missing required field(s) {missing}", rec)

    def check_str(key: str) -> None:
        v = rec[key]
        if not isinstance(v, str):
            raise _fact_error(f"{kind}.{key} must be a string, got {_type_name(v)}", rec)
        if not v:
            raise _fact_error(f"{kind}.{key} must not be empty", rec)

    if kind == "entity":
        check_str("id")
        check_str("type")
        if "attrs" in rec:
            attrs = rec["attrs"]
            if not isinstance(attrs, dict):
                raise _fact_error(f"entity.attrs must be an object, got {_type_name(attrs)}", rec)
            _check_json_value(attrs, "entity.attrs", rec)
    else:
        check_str("name")
        check_str("from")
        to = rec["to"]
        if isinstance(to, str):
            check_str("to")
        elif isinstance(to, list):
            if not to:
                raise _fact_error("relation.to must not be an empty list", rec)
            for i, t in enumerate(to):
                if not isinstance(t, str) or not t:
                    raise _fact_error(f"relation.to[{i}] must be a non-empty string", rec)
        else:
            raise _fact_error(
                f"relation.to must be a string or a list of strings, got {_type_name(to)}", rec
            )
    check_str("source_file")
    line = rec["line"]
    if isinstance(line, bool) or not isinstance(line, int):
        raise _fact_error(f"{kind}.line must be an integer, got {_type_name(line)}", rec)
    if line < 0:
        raise _fact_error(f"{kind}.line must be >= 0, got {line}", rec)


# ── Context ──────────────────────────────────────────────────────────────────


class ExtractorContext:
    """Collects `Fact IR` entities and relations and emits them deterministically."""

    def __init__(self, project_root: str, options: dict[str, Any] | None = None) -> None:
        self.project_root = project_root
        self.options: dict[str, Any] = options if options is not None else {}
        self._entities: list[dict[str, Any]] = []
        self._relations: list[dict[str, Any]] = []
        self._seen_entities: set[str] = set()
        self._seen_relations: set[str] = set()

    @classmethod
    def from_payload(cls, payload: Payload) -> ExtractorContext:
        """Context bound to a validated payload (`options` is a private deep copy)."""
        return cls(payload.project_root, copy.deepcopy(payload.options))

    def rel_path(self, abs_path: str) -> str:
        """Returns the `/`-separated path of `abs_path` relative to `project_root`.

        Accepts POSIX and Windows-style (`C:\\proj\\a.py`) paths; relative input is taken as
        already relative to `project_root`. Paths outside the root keep their `..` segments.
        """
        return _relative_to_root(abs_path, self.project_root)

    def normalize_source_file(self, source_file: str) -> str:
        """Normalizes a fact's `source_file`: project-relative, `/` separators, no `./`.

        Raises `ExtractionError` if it is empty, escapes `project_root` or is on another drive.
        """
        if not isinstance(source_file, str) or not source_file.strip():
            raise ExtractionError("source_file must be a non-empty string")
        try:
            rel = self.rel_path(source_file)
        except ValueError:
            raise ExtractionError(
                f"source_file {source_file!r} is outside project_root {self.project_root!r}"
            ) from None
        if rel in ("", ".") or rel == ".." or rel.startswith("../"):
            raise ExtractionError(
                f"source_file {source_file!r} does not name a file inside project_root "
                f"{self.project_root!r}"
            )
        return rel

    def emit(self, record: dict[str, Any]) -> None:
        """Validates and records one raw `entity`/`relation` dict (also used by `entity()`)."""
        validate_fact(record)
        rec = dict(record)
        try:
            rec["source_file"] = self.normalize_source_file(rec["source_file"])
        except ExtractionError as e:
            raise ExtractionError(e.message, file=None, line=rec["line"]) from None
        if rec["kind"] == "entity":
            rec["attrs"] = copy.deepcopy(rec.get("attrs") or {})
            key = json.dumps(rec, sort_keys=True, allow_nan=False)
            if key not in self._seen_entities:
                self._seen_entities.add(key)
                self._entities.append(rec)
        else:
            rec["to"] = list(rec["to"]) if isinstance(rec["to"], list) else rec["to"]
            key = json.dumps(rec, sort_keys=True, allow_nan=False)
            if key not in self._seen_relations:
                self._seen_relations.add(key)
                self._relations.append(rec)

    def entity(
        self,
        *,
        id: str,
        type: str,
        attrs: dict[str, Any] | None = None,
        source_file: str,
        line: int,
    ) -> None:
        """Records one `Fact IR` entity."""
        self.emit(
            {
                "kind": "entity",
                "id": id,
                "type": type,
                "attrs": {} if attrs is None else attrs,
                "source_file": source_file,
                "line": line,
            }
        )

    def relation(
        self,
        *,
        name: str,
        from_id: str,
        to_id: str | list[str],
        source_file: str,
        line: int,
    ) -> None:
        """Records one `Fact IR` relation (single target or list of targets)."""
        self.emit(
            {
                "kind": "relation",
                "name": name,
                "from": from_id,
                "to": to_id,
                "source_file": source_file,
                "line": line,
            }
        )

    def flush(self, stream=None) -> None:
        """Emits the Fact IR v1 header and all collected facts in deterministic order."""
        out = stream or sys.stdout
        lines = [
            json.dumps(
                {"kind": "header", "schema_version": FACT_IR_SCHEMA_VERSION},
                sort_keys=True,
            )
        ]
        # Total order (ties broken on the serialized attrs / targets) so incremental and clean
        # runs produce byte-identical streams regardless of handler/insertion order.
        entities = sorted(
            self._entities,
            key=lambda e: (
                e["type"],
                e["id"],
                e["source_file"],
                e["line"],
                json.dumps(e["attrs"], sort_keys=True),
            ),
        )
        relations = sorted(
            self._relations,
            key=lambda r: (
                r["name"],
                r["from"],
                json.dumps(r["to"]),
                r["source_file"],
                r["line"],
            ),
        )
        for rec in entities:
            lines.append(json.dumps(rec, sort_keys=True, allow_nan=False))
        for rec in relations:
            lines.append(json.dumps(rec, sort_keys=True, allow_nan=False))
        out.write("\n".join(lines) + "\n")


# ── Entry point ──────────────────────────────────────────────────────────────


def _one_line(text: str) -> str:
    return " ".join(part.strip() for part in text.splitlines() if part.strip()) or "(no message)"


def _format_error(
    message: str, file: str | None, line: int | None, ctx: ExtractorContext | None
) -> str:
    if file is not None and ctx is not None and _is_absolute(file):
        try:
            file = ctx.rel_path(file)
        except ValueError:
            pass
    loc = ""
    if file:
        loc = file if line is None else f"{file}:{line}"
        loc += ": "
    return f"error: {loc}{_one_line(message)}"


def run_extractor(
    handler: Callable[[ExtractorContext, str, str], None],
    stream=None,
    out=None,
    err=None,
) -> int:
    """Entrypoint wrapper. Reads and validates the stdin payload, calls
    `handler(ctx, abs_path, rel_path)` once per file in `payload.files()` (sorted) and writes
    deterministic Fact IR v1 JSONL to `out` (stdout). Returns the process exit code.

    On success: Fact IR is written, returns 0. On `PayloadError`, `ExtractionError` or any
    unexpected exception from the handler: nothing is written to `out`, one
    `error: <file>:<line>: <message>` line (plus a traceback for unexpected exceptions) goes
    to `err` (stderr), and 1 is returned. `SystemExit`/`KeyboardInterrupt` propagate.
    """
    err_stream = err if err is not None else sys.stderr
    ctx: ExtractorContext | None = None
    current_rel: str | None = None
    buf = io.StringIO()
    try:
        payload = read_payload(stream)
        ctx = ExtractorContext.from_payload(payload)
        for abs_path in payload.files():
            try:
                current_rel = ctx.rel_path(abs_path)
            except ValueError as e:
                raise PayloadError(f"invalid payload: {e}") from None
            handler(ctx, abs_path, current_rel)
        current_rel = None
        ctx.flush(buf)
    except PayloadError as e:
        err_stream.write(_format_error(str(e), None, None, ctx) + "\n")
        return 1
    except ExtractionError as e:
        file = e.file if e.file is not None else current_rel
        line = e.line if e.file is not None or current_rel is not None else None
        err_stream.write(_format_error(e.message, file, line, ctx) + "\n")
        return 1
    except Exception as e:  # noqa: BLE001 - any handler bug must fail the run, never emit partial facts
        err_stream.write(
            _format_error(f"unexpected {type(e).__name__}: {e}", current_rel, None, ctx) + "\n"
        )
        traceback.print_exc(file=err_stream)
        return 1

    target = out if out is not None else sys.stdout
    target.write(buf.getvalue())
    try:
        target.flush()
    except AttributeError:
        pass
    return 0
