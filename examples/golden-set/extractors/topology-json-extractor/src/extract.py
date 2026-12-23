#!/usr/bin/env python3
"""Zero-dependency reference per-file JSON topology extractor emitting siv Fact IR (JSONL).

Uses only Python's standard library (`json`) and the vendored `siv_extractor.py` mini-SDK.
Reads JSON files containing either a single topology object or a top-level array of topology
objects (`Deployment`, `Service`, `Ingress`) and emits `topology.*` entities and relations.

Fails closed on malformed JSON, duplicate object keys, non-finite numbers, missing required
fields, or wrong field types.
"""

from __future__ import annotations

import json
import math
import sys
from typing import Any

from siv_extractor import ExtractionError, ExtractorContext, run_extractor

KINDS = ("Deployment", "Service", "Ingress")
RELATION_BY_KIND = {
    "Service": ("fronts", "topology.Service.fronts"),
    "Ingress": ("exposes", "topology.Ingress.exposes"),
}


def _line_at(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def _skip_ws(text: str, idx: int) -> int:
    length = len(text)
    while idx < length and text[idx] in " \t\r\n":
        idx += 1
    return idx


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate object key {key!r}")
        obj[key] = value
    return obj


def _reject_constant(name: str) -> Any:
    raise ValueError(f"non-finite number {name} is not valid JSON")


def _parse_documents(text: str, rel_path: str) -> list[tuple[dict[str, Any], int]]:
    decoder = json.JSONDecoder(
        object_pairs_hook=_reject_duplicate_keys,
        parse_constant=_reject_constant,
    )
    idx = _skip_ws(text, 0)
    if idx >= len(text):
        raise ExtractionError("JSON file is empty", file=rel_path, line=1)

    docs: list[tuple[dict[str, Any], int]] = []
    try:
        if text[idx] == "[":
            idx = _skip_ws(text, idx + 1)
            if idx < len(text) and text[idx] == "]":
                idx = _skip_ws(text, idx + 1)
            else:
                while True:
                    if idx >= len(text):
                        raise ExtractionError(
                            "unterminated JSON array",
                            file=rel_path,
                            line=_line_at(text, len(text)),
                        )
                    obj_line = _line_at(text, idx)
                    doc, idx = decoder.raw_decode(text, idx)
                    if not isinstance(doc, dict):
                        raise ExtractionError(
                            "topology array elements must be JSON objects",
                            file=rel_path,
                            line=obj_line,
                        )
                    docs.append((doc, obj_line))
                    idx = _skip_ws(text, idx)
                    if idx >= len(text):
                        raise ExtractionError(
                            "unterminated JSON array",
                            file=rel_path,
                            line=_line_at(text, len(text)),
                        )
                    if text[idx] == ",":
                        idx = _skip_ws(text, idx + 1)
                        continue
                    if text[idx] == "]":
                        idx = _skip_ws(text, idx + 1)
                        break
                    raise ExtractionError(
                        f"expected ',' or ']' in JSON array, got {text[idx]!r}",
                        file=rel_path,
                        line=_line_at(text, idx),
                    )
        else:
            obj_line = _line_at(text, idx)
            doc, idx = decoder.raw_decode(text, idx)
            if not isinstance(doc, dict):
                raise ExtractionError(
                    "top-level JSON value must be an object or an array of objects",
                    file=rel_path,
                    line=obj_line,
                )
            docs.append((doc, obj_line))
            idx = _skip_ws(text, idx)
    except json.JSONDecodeError as exc:
        raise ExtractionError(f"JSON error: {exc.msg}", file=rel_path, line=exc.lineno) from None
    except ValueError as exc:
        raise ExtractionError(f"JSON error: {exc}", file=rel_path, line=_line_at(text, idx)) from None

    if idx != len(text):
        raise ExtractionError(
            "unexpected trailing content after JSON value",
            file=rel_path,
            line=_line_at(text, idx),
        )
    return docs


def _lookup(doc: dict[str, Any], field: str, nested: str, rel_path: str, line: int) -> Any:
    if field in doc:
        return doc[field]
    inner = doc.get(nested)
    if inner is None:
        return None
    if not isinstance(inner, dict):
        raise ExtractionError(
            f"`{nested}` must be an object, got {type(inner).__name__}",
            file=rel_path,
            line=line,
        )
    return inner.get(field)


def _require_str(value: Any, what: str, rel_path: str, line: int, non_empty: bool = False) -> str:
    if not isinstance(value, str):
        raise ExtractionError(
            f"`{what}` must be a string, got {type(value).__name__} {value!r}",
            file=rel_path,
            line=line,
        )
    if non_empty and not value:
        raise ExtractionError(f"`{what}` must not be empty", file=rel_path, line=line)
    return value


def _relation_targets(value: Any, field: str, rel_path: str, line: int) -> list[str]:
    if value is None:
        return []
    items = value if isinstance(value, list) else [value]
    return [_require_str(item, field, rel_path, line, non_empty=True) for item in items]


def _extract_document(ctx: ExtractorContext, doc: dict[str, Any], rel_path: str, line: int) -> None:
    if "kind" not in doc or doc["kind"] is None:
        return
    kind = _require_str(doc["kind"], "kind", rel_path, line)
    if kind not in KINDS:
        return

    name_value = _lookup(doc, "name", "metadata", rel_path, line)
    if name_value is None:
        raise ExtractionError(
            f"`{kind}` object has no `name` (or `metadata.name`)",
            file=rel_path,
            line=line,
        )
    name = _require_str(name_value, "name", rel_path, line, non_empty=True)

    attrs: dict[str, Any] = {"name": name}
    tier = _lookup(doc, "tier", "spec", rel_path, line)
    if tier is not None:
        attrs["tier"] = _require_str(tier, "tier", rel_path, line, non_empty=True)

    timeout = _lookup(doc, "timeout_ms", "spec", rel_path, line)
    if timeout is not None:
        if isinstance(timeout, float) and not math.isfinite(timeout):
            raise ExtractionError("`timeout_ms` must be a finite number", file=rel_path, line=line)
        if not isinstance(timeout, (bool, int, float, str)):
            raise ExtractionError(
                f"`timeout_ms` must be a scalar, got {type(timeout).__name__}",
                file=rel_path,
                line=line,
            )
        # Preserve JSON scalar type so the host data-quality check reports non-integers against Int.
        attrs["timeout_ms"] = timeout

    ent_id = f"topology:{name}"
    ctx.entity(
        id=ent_id,
        type=f"topology.{kind}",
        attrs=attrs,
        source_file=rel_path,
        line=line,
    )

    rel_spec = RELATION_BY_KIND.get(kind)
    if rel_spec is not None:
        field, rel_name = rel_spec
        raw_targets = _lookup(doc, field, "spec", rel_path, line)
        for target in _relation_targets(raw_targets, field, rel_path, line):
            ctx.relation(
                name=rel_name,
                from_id=ent_id,
                to_id=f"topology:{target}",
                source_file=rel_path,
                line=line,
            )


def handle_file(ctx: ExtractorContext, abs_path: str, rel_path: str) -> None:
    try:
        with open(abs_path, "r", encoding="utf-8") as fh:
            text = fh.read()
    except (OSError, UnicodeDecodeError) as exc:
        raise ExtractionError(str(exc), file=rel_path, line=1) from None

    for doc, line in _parse_documents(text, rel_path):
        _extract_document(ctx, doc, rel_path, line)


def main() -> int:
    return run_extractor(handle_file)


if __name__ == "__main__":
    sys.exit(main())
