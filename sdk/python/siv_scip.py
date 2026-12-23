"""Zero-dependency SCIP Protobuf index reader for `siv` extractors (ADR-012).

Enables the **Native AST + SCIP** pattern across any language supported by a SCIP
indexer (`scip-python`, `scip-typescript`, `scip-go`, `rust-analyzer scip`, `scip-java`):
- Native AST handles local syntactic structure (loops, `with`, callbacks, decorators).
- `ScipIndex` handles compiler-grade cross-file symbol resolution, types, and
  interface/Protocol implementations without rewriting a type checker.

Implements the official `scip.proto` binary wire format directly so extractors
require zero external Python dependencies (not even `protobuf`).

Robustness contract: a truncated or corrupt index never yields garbage or an
`IndexError`; every read is bounds-checked against its enclosing message and a
`ScipFormatError` naming the problem is raised instead. Columns follow each document's
`position_encoding` (UTF-8 bytes / UTF-16 code units / UTF-32 code points) and are
converted to the unit requested at load time (`column_unit`, UTF-8 bytes by default, which
is what Python's `ast` `col_offset` uses).
"""

from __future__ import annotations

import os
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import NamedTuple
from urllib.parse import unquote, urlparse

ROLE_DEFINITION = 0x1
ROLE_IMPORT = 0x2
ROLE_WRITE_ACCESS = 0x4
ROLE_READ_ACCESS = 0x8
ROLE_GENERATED = 0x10
ROLE_TEST = 0x20

# `scip.proto` `PositionEncoding` enum values -> column unit names.
_ENCODING_NAMES = {0: "unspecified", 1: "utf8", 2: "utf16", 3: "utf32"}
COLUMN_UNITS = ("utf8", "utf16", "utf32")


class ScipError(ValueError):
    """Base class for SCIP reading problems."""


class ScipFormatError(ScipError):
    """The index is truncated, corrupt or violates `scip.proto` invariants."""


class ScipSourceError(ScipError):
    """Source text needed to convert columns between position encodings is unavailable."""


class ScipOccurrence(NamedTuple):
    # A NamedTuple (immutable, attribute access) rather than a frozen dataclass: construction
    # is ~5x cheaper, which dominates the load time of indexes with millions of occurrences.
    symbol: str
    start_line: int  # 0-based
    start_col: int   # 0-based, in the unit chosen at load (`column_unit`) once queried via ScipIndex
    end_line: int    # 0-based
    end_col: int     # 0-based (exclusive), same unit as `start_col`
    roles: int = 0

    @property
    def is_definition(self) -> bool:
        return bool(self.roles & ROLE_DEFINITION)

    @property
    def is_import(self) -> bool:
        return bool(self.roles & ROLE_IMPORT)

    @property
    def is_multiline(self) -> bool:
        return self.end_line != self.start_line


@dataclass(frozen=True)
class ScipRelationship:
    symbol: str
    is_reference: bool = False
    is_implementation: bool = False
    is_type_definition: bool = False
    is_definition: bool = False


@dataclass
class ScipSymbolInfo:
    symbol: str
    display_name: str = ""
    enclosing_symbol: str = ""
    relationships: list[ScipRelationship] = field(default_factory=list)


@dataclass(frozen=True)
class ParsedScipSymbol:
    raw: str
    scheme: str
    manager: str
    package: str
    version: str
    module: str
    owner_type: str
    name: str
    is_local: bool
    is_param: bool = False

    def canonical_id(self) -> str:
        if self.is_local:
            return self.raw
        parts = [p for p in (self.module, self.owner_type, self.name) if p]
        return ".".join(parts) if parts else self.raw


# ── Minimal Protobuf Wire Decoder ─────────────────────────────────────────────
#
# Every function takes `(buf, pos, end)`: `buf` is the whole index as `bytes`, `[pos, end)` the
# extent of the message being decoded. Nothing is sliced (no per-field copies) and no read may
# cross `end`, so a corrupt length can never leak into a sibling message.

_MAX_VARINT_BYTES = 10


def _truncated(what: str, pos: int) -> ScipFormatError:
    return ScipFormatError(f"truncated SCIP index: {what} at byte offset {pos}")


def _read_varint(buf: bytes, pos: int, end: int) -> tuple[int, int]:
    """Decodes one varint at `pos` (bounded by `end`); returns `(value, new_pos)`."""
    if pos >= end:
        raise _truncated("varint starts past the end of its message", pos)
    b = buf[pos]
    if b < 0x80:  # fast path: values below 128 (tags, small lengths, roles, columns)
        return b, pos + 1
    result = b & 0x7F
    shift = 7
    pos += 1
    limit = min(end, pos + _MAX_VARINT_BYTES - 1)
    while pos < limit:
        b = buf[pos]
        pos += 1
        result |= (b & 0x7F) << shift
        if b < 0x80:
            return result, pos
        shift += 7
    if pos < end:
        raise ScipFormatError(f"invalid SCIP index: varint longer than 10 bytes at byte offset {pos}")
    raise _truncated("varint is cut off", pos)


def _read_len(buf: bytes, pos: int, end: int) -> tuple[int, int]:
    """Reads a length prefix and checks the payload fits in `[pos, end)`; returns `(stop, pos)`
    where `pos` is the payload start and `stop` its exclusive end."""
    length, pos = _read_varint(buf, pos, end)
    stop = pos + length
    if stop > end:
        raise _truncated(f"length-delimited field of {length} bytes overruns its message", pos)
    return stop, pos


def _read_str(buf: bytes, pos: int, end: int) -> tuple[str, int]:
    """Reads a length-delimited UTF-8 string; returns `(text, new_pos)`."""
    stop, pos = _read_len(buf, pos, end)
    try:
        return buf[pos:stop].decode("utf-8"), stop
    except UnicodeDecodeError as e:
        raise ScipFormatError(f"invalid SCIP index: string at byte offset {pos} is not UTF-8 ({e.reason})") from None


def _to_int32(val: int) -> int:
    val &= 0xFFFFFFFF
    return val - 0x100000000 if val & 0x80000000 else val


def _skip_field(buf: bytes, pos: int, end: int, wire_type: int) -> int:
    if wire_type == 0:  # varint
        _, pos = _read_varint(buf, pos, end)
        return pos
    if wire_type == 1:  # 64-bit
        if pos + 8 > end:
            raise _truncated("fixed64 field", pos)
        return pos + 8
    if wire_type == 2:  # length-delimited
        stop, _ = _read_len(buf, pos, end)
        return stop
    if wire_type == 5:  # 32-bit
        if pos + 4 > end:
            raise _truncated("fixed32 field", pos)
        return pos + 4
    raise ScipFormatError(f"invalid SCIP index: unsupported protobuf wire type {wire_type} at byte offset {pos}")


def _decode_packed_int32s(buf: bytes, pos: int, end: int, out: list[int]) -> None:
    while pos < end:
        b = buf[pos]
        if b < 0x80:
            out.append(b)
            pos += 1
        else:
            v, pos = _read_varint(buf, pos, end)
            out.append(_to_int32(v))


def _decode_occurrence(buf: bytes, pos: int, end: int) -> ScipOccurrence | None:
    symbol = ""
    roles = 0
    raw_range: list[int] = []
    while pos < end:
        tag = buf[pos]
        if tag < 0x80:
            pos += 1
        else:
            tag, pos = _read_varint(buf, pos, end)
        fnum = tag >> 3
        wtype = tag & 7
        if fnum == 1 and wtype == 2:
            stop, pos = _read_len(buf, pos, end)
            _decode_packed_int32s(buf, pos, stop, raw_range)
            pos = stop
        elif fnum == 1 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            raw_range.append(_to_int32(v))
        elif fnum == 2 and wtype == 2:
            symbol, pos = _read_str(buf, pos, end)
        elif fnum == 3 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            roles = _to_int32(v)
        else:
            pos = _skip_field(buf, pos, end, wtype)

    if not symbol:
        return None
    n = len(raw_range)
    if n == 3:
        sl, sc, ec = raw_range
        el = sl
    elif n == 4:
        sl, sc, el, ec = raw_range
    else:
        raise ScipFormatError(
            f"invalid SCIP index: occurrence of {symbol!r} has a range of {n} integers (expected 3 or 4)"
        )
    if sl < 0 or sc < 0 or el < sl or (el == sl and ec < sc):
        raise ScipFormatError(
            f"invalid SCIP index: occurrence of {symbol!r} has an invalid range {raw_range}"
        )
    return ScipOccurrence(symbol=symbol, start_line=sl, start_col=sc, end_line=el, end_col=ec, roles=roles)


def _decode_relationship(buf: bytes, pos: int, end: int) -> ScipRelationship:
    symbol = ""
    is_ref = is_impl = is_tdef = is_def = False
    while pos < end:
        tag, pos = _read_varint(buf, pos, end)
        fnum, wtype = tag >> 3, tag & 7
        if fnum == 1 and wtype == 2:
            symbol, pos = _read_str(buf, pos, end)
        elif fnum == 2 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            is_ref = bool(v)
        elif fnum == 3 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            is_impl = bool(v)
        elif fnum == 4 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            is_tdef = bool(v)
        elif fnum == 5 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            is_def = bool(v)
        else:
            pos = _skip_field(buf, pos, end, wtype)
    return ScipRelationship(
        symbol=symbol,
        is_reference=is_ref,
        is_implementation=is_impl,
        is_type_definition=is_tdef,
        is_definition=is_def,
    )


def _decode_symbol_info(buf: bytes, pos: int, end: int) -> ScipSymbolInfo | None:
    symbol = ""
    display_name = ""
    enclosing_symbol = ""
    relationships: list[ScipRelationship] = []
    while pos < end:
        tag, pos = _read_varint(buf, pos, end)
        fnum, wtype = tag >> 3, tag & 7
        if fnum == 1 and wtype == 2:
            symbol, pos = _read_str(buf, pos, end)
        elif fnum == 4 and wtype == 2:
            stop, pos = _read_len(buf, pos, end)
            relationships.append(_decode_relationship(buf, pos, stop))
            pos = stop
        elif fnum == 6 and wtype == 2:
            display_name, pos = _read_str(buf, pos, end)
        elif fnum == 8 and wtype == 2:
            enclosing_symbol, pos = _read_str(buf, pos, end)
        else:
            pos = _skip_field(buf, pos, end, wtype)
    if not symbol:
        return None
    return ScipSymbolInfo(
        symbol=symbol,
        display_name=display_name,
        enclosing_symbol=enclosing_symbol,
        relationships=relationships,
    )


@dataclass
class _Document:
    rel_path: str = ""
    language: str = ""
    encoding: str = "unspecified"
    text: str | None = None
    occurrences: list[ScipOccurrence] = field(default_factory=list)
    symbols: list[ScipSymbolInfo] = field(default_factory=list)


def _decode_document(buf: bytes, pos: int, end: int) -> _Document:
    doc = _Document()
    while pos < end:
        tag = buf[pos]
        if tag < 0x80:
            pos += 1
        else:
            tag, pos = _read_varint(buf, pos, end)
        fnum = tag >> 3
        wtype = tag & 7
        if fnum == 2 and wtype == 2:
            stop, pos = _read_len(buf, pos, end)
            occ = _decode_occurrence(buf, pos, stop)
            if occ is not None:
                doc.occurrences.append(occ)
            pos = stop
        elif fnum == 1 and wtype == 2:
            doc.rel_path, pos = _read_str(buf, pos, end)
        elif fnum == 3 and wtype == 2:
            stop, pos = _read_len(buf, pos, end)
            si = _decode_symbol_info(buf, pos, stop)
            if si is not None:
                doc.symbols.append(si)
            pos = stop
        elif fnum == 4 and wtype == 2:
            doc.language, pos = _read_str(buf, pos, end)
        elif fnum == 5 and wtype == 2:
            doc.text, pos = _read_str(buf, pos, end)
        elif fnum == 6 and wtype == 0:
            v, pos = _read_varint(buf, pos, end)
            name = _ENCODING_NAMES.get(v)
            if name is None:
                raise ScipFormatError(f"invalid SCIP index: unknown position_encoding {v}")
            doc.encoding = name
        else:
            pos = _skip_field(buf, pos, end, wtype)
    doc.rel_path = doc.rel_path.replace("\\", "/")
    return doc


def _decode_metadata_project_root(buf: bytes, pos: int, end: int) -> str:
    root = ""
    while pos < end:
        tag, pos = _read_varint(buf, pos, end)
        fnum, wtype = tag >> 3, tag & 7
        if fnum == 3 and wtype == 2:  # Metadata.project_root
            root, pos = _read_str(buf, pos, end)
        else:
            pos = _skip_field(buf, pos, end, wtype)
    return root


# ── Column conversion between position encodings ──────────────────────────────


def _unit_width(ch: str, unit: str) -> int:
    if unit == "utf8":
        return len(ch.encode("utf-8"))
    if unit == "utf16":
        return 2 if ord(ch) > 0xFFFF else 1
    return 1  # utf32: one code point


def convert_column(line: str, col: int, src: str, dst: str) -> int:
    """Converts offset `col` within `line` from position encoding `src` to `dst`.

    `src`/`dst` are `"utf8"` (bytes), `"utf16"` (code units) or `"utf32"` (code points).
    ASCII lines are identical in every encoding. A column pointing inside a multi-unit
    character is invalid and raises `ScipFormatError`; one past the end of the line maps 1:1.
    """
    if src == dst or col == 0 or line.isascii():
        return col
    s = d = 0
    for ch in line:
        if s == col:
            return d
        s += _unit_width(ch, src)
        d += _unit_width(ch, dst)
        if s > col:
            raise ScipFormatError(f"column {col} ({src}) falls inside a character of {line!r}")
    if s == col:
        return d
    return d + (col - s)


def _file_uri_to_path(uri: str) -> str | None:
    try:
        parsed = urlparse(uri)
    except ValueError:  # malformed URI: `project_root` is only a fallback source location
        return None
    if parsed.scheme != "file":
        return None
    path = unquote(parsed.path)
    if os.name == "nt" and len(path) > 2 and path[0] == "/" and path[2] == ":":
        path = path[1:]
    return path or None


def _normalize_doc_lookup(rel_path: str) -> str:
    """Normalizes a project-relative path for index lookup: `/` separators, leading `./`
    segments removed (`removeprefix`, never `lstrip`: `.github/x.py` keeps its dot)."""
    norm = rel_path.replace("\\", "/")
    while norm.startswith("./"):
        norm = norm.removeprefix("./")
    return norm


def _is_safe_relative_doc_path(path: str) -> bool:
    """True iff a `/`-separated path is non-empty, relative, and contains no `..` segment."""
    if not path or path.startswith("/"):
        return False
    if len(path) >= 2 and path[0].isalpha() and path[1] == ":":
        return False
    if os.path.isabs(path):
        return False
    return ".." not in path.split("/")


# ── SCIP Symbol String Parser ─────────────────────────────────────────────────

def parse_scip_symbol(symbol: str) -> ParsedScipSymbol:
    r"""Parses a SCIP symbol string into `(scheme, manager, package, version, module, owner_type, name)`.

    Example:
      `scip-python python kairos 0.1.0 \`app.plataforma.infra.esquemas\`/Correo#enviar().`
      -> module="app.plataforma.infra.esquemas", owner_type="Correo", name="enviar"
    """
    if symbol.startswith("local "):
        return ParsedScipSymbol(symbol, "local", "", "", "", "", "", symbol, True, False)

    parts = symbol.split(" ", 4)
    if len(parts) < 5:
        return ParsedScipSymbol(symbol, "", "", "", "", "", "", symbol, False, False)

    scheme, manager, package, version, desc = parts
    # Parse descriptors separated by `/`, `#`, `.`, `().`, `(param)` while respecting backticks.
    tokens: list[tuple[str, str]] = []
    cur: list[str] = []
    in_backtick = False
    i = 0
    n = len(desc)
    while i < n:
        ch = desc[i]
        if ch == "`":
            if in_backtick and i + 1 < n and desc[i + 1] == "`":
                cur.append("`")
                i += 2
                continue
            in_backtick = not in_backtick
            i += 1
            continue
        if not in_backtick:
            if ch == "/":
                tokens.append(("ns", "".join(cur)))
                cur = []
                i += 1
                continue
            if ch == "#":
                tokens.append(("type", "".join(cur)))
                cur = []
                i += 1
                continue
            if ch == "(" and not cur:
                # Parameter descriptor like `(tx)` or `(self)`
                close = desc.find(")", i + 1)
                if close != -1:
                    tokens.append(("param", desc[i + 1 : close]))
                    i = close + 1
                    continue
            if ch == "(" and cur:
                # Method/function descriptor: `foo().` or `foo(disambig).`
                close = desc.find(")", i + 1)
                if close != -1:
                    tokens.append(("method", "".join(cur)))
                    cur = []
                    i = close + 1
                    if i < n and desc[i] == ".":
                        i += 1
                    continue
            if ch == "." and cur:
                tokens.append(("term", "".join(cur)))
                cur = []
                i += 1
                continue
        cur.append(ch)
        i += 1
    if cur:
        tokens.append(("term", "".join(cur)))

    is_param = bool(tokens and tokens[-1][0] == "param")
    namespaces = [t for k, t in tokens if k == "ns" and t]
    types = [t for k, t in tokens if k == "type" and t]
    members = [t for k, t in tokens if k in {"method", "term", "param"} and t]

    module = ".".join(namespaces)
    owner_type = types[-1] if types else ""
    name = members[-1] if members else (types[-1] if types else "")
    if not members and types:
        owner_type = types[-2] if len(types) >= 2 else ""

    return ParsedScipSymbol(
        raw=symbol,
        scheme=scheme,
        manager=manager,
        package=package,
        version=version,
        module=module,
        owner_type=owner_type,
        name=name,
        is_local=False,
        is_param=is_param,
    )


# ── High-Level ScipIndex ──────────────────────────────────────────────────────

class ScipIndex:
    """In-memory queryable view of a SCIP binary index (`index.scip`).

    Occurrence columns returned by the query methods are expressed in `column_unit`
    (`"utf8"` bytes by default, matching Python `ast`; `"utf16"`, `"utf32"` also accepted;
    `None` returns the raw columns of each document unconverted). Converting a document whose
    `position_encoding` differs from `column_unit` needs its source text: the document's
    embedded `text`, else `source_root / relative_path`, else `Metadata.project_root`.
    When the text is needed but cannot be found a `ScipSourceError` is raised instead of
    returning columns that are silently wrong on non-ASCII lines.
    """

    def __init__(self, *, source_root: str | Path | None = None, column_unit: str | None = "utf8") -> None:
        if column_unit is not None and column_unit not in COLUMN_UNITS:
            raise ValueError(f"column_unit must be one of {COLUMN_UNITS} or None, got {column_unit!r}")
        self.column_unit = column_unit
        self.source_root = Path(source_root) if source_root is not None else None
        self.metadata_project_root: str | None = None
        # Raw occurrences per document, columns in that document's own `position_encodings` unit.
        self.documents: dict[str, list[ScipOccurrence]] = {}
        self.position_encodings: dict[str, str] = {}  # doc path -> utf8|utf16|utf32|unspecified
        self._doc_text: dict[str, str] = {}
        self._line_cache: dict[str, dict[int, list[ScipOccurrence]]] = {}
        self._source_lines: dict[str, list[str]] = {}
        self.symbols: dict[str, ScipSymbolInfo] = {}
        self.definitions: dict[str, tuple[str, int]] = {}  # symbol -> (rel_path, line_1based)
        self._implementations: dict[str, set[str]] = defaultdict(set)  # iface_sym -> {impl_sym}
        self._project_packages: set[str] = set()
        self._doc_path_cache: dict[str, str | None] = {}

    @classmethod
    def load(
        cls,
        path: str | Path,
        *,
        source_root: str | Path | None = None,
        column_unit: str | None = "utf8",
    ) -> ScipIndex:
        return cls.loads(Path(path).read_bytes(), source_root=source_root, column_unit=column_unit)

    @classmethod
    def loads(
        cls,
        data: bytes,
        *,
        source_root: str | Path | None = None,
        column_unit: str | None = "utf8",
    ) -> ScipIndex:
        """Parses a serialized SCIP `Index`; raises `ScipFormatError` on truncated/corrupt data."""
        buf = bytes(data)
        idx = cls(source_root=source_root, column_unit=column_unit)
        pos = 0
        end = len(buf)
        while pos < end:
            tag, pos = _read_varint(buf, pos, end)
            fnum, wtype = tag >> 3, tag & 7
            if fnum == 2 and wtype == 2:  # Document
                stop, pos = _read_len(buf, pos, end)
                idx._ingest_document(_decode_document(buf, pos, stop))
                pos = stop
            elif fnum == 3 and wtype == 2:  # external_symbols
                stop, pos = _read_len(buf, pos, end)
                si = _decode_symbol_info(buf, pos, stop)
                if si is not None:
                    idx._ingest_symbol_info(si)
                pos = stop
            elif fnum == 1 and wtype == 2:  # Metadata
                stop, pos = _read_len(buf, pos, end)
                root = _decode_metadata_project_root(buf, pos, stop)
                idx.metadata_project_root = _file_uri_to_path(root) if root else None
                pos = stop
            else:
                pos = _skip_field(buf, pos, end, wtype)
        return idx

    def _ingest_document(self, doc: _Document) -> None:
        rel_path = doc.rel_path
        if rel_path in self.documents:
            # Merged indexes may repeat a path: merge instead of silently dropping the first.
            if self.position_encodings[rel_path] != doc.encoding:
                raise ScipFormatError(
                    f"invalid SCIP index: document {rel_path!r} appears twice with different position encodings"
                )
            self.documents[rel_path].extend(doc.occurrences)
        else:
            self.documents[rel_path] = doc.occurrences
            self.position_encodings[rel_path] = doc.encoding
        if doc.text is not None:
            self._doc_text.setdefault(rel_path, doc.text)
        definitions = self.definitions
        for occ in doc.occurrences:
            if occ.roles & ROLE_DEFINITION:
                symbol = occ.symbol
                if symbol not in definitions and not symbol.startswith("local "):
                    definitions[symbol] = (rel_path, occ.start_line + 1)
                    parts = symbol.split(" ", 4)  # scheme manager package version descriptors
                    if len(parts) == 5 and parts[2]:
                        self._project_packages.add(parts[2])
        for si in doc.symbols:
            self._ingest_symbol_info(si)

    def _ingest_symbol_info(self, si: ScipSymbolInfo) -> None:
        existing = self.symbols.get(si.symbol)
        if existing is None:
            self.symbols[si.symbol] = ScipSymbolInfo(
                symbol=si.symbol,
                display_name=si.display_name,
                enclosing_symbol=si.enclosing_symbol,
                relationships=list(dict.fromkeys(si.relationships)),
            )
        else:
            if not existing.display_name and si.display_name:
                existing.display_name = si.display_name
            if not existing.enclosing_symbol and si.enclosing_symbol:
                existing.enclosing_symbol = si.enclosing_symbol
            seen = set(existing.relationships)
            for rel in si.relationships:
                if rel not in seen:
                    existing.relationships.append(rel)
                    seen.add(rel)
        for rel in si.relationships:
            if rel.is_implementation and rel.symbol:
                self._implementations[rel.symbol].add(si.symbol)

    # ── column handling ───────────────────────────────────────────────────────

    def _needs_conversion(self, doc_path: str) -> str | None:
        """Source unit when `doc_path`'s columns must be converted to `column_unit`, else None."""
        if self.column_unit is None:
            return None
        enc = self.position_encodings.get(doc_path, "unspecified")
        if enc == "unspecified":
            enc = "utf8"  # no declared encoding: columns are taken as-is (see README)
        return None if enc == self.column_unit else enc

    def _lines_of(self, doc_path: str) -> list[str]:
        cached = self._source_lines.get(doc_path)
        if cached is not None:
            return cached
        text = self._doc_text.get(doc_path)
        if text is None:
            norm_doc = doc_path.replace("\\", "/")
            if _is_safe_relative_doc_path(norm_doc):
                roots = [r for r in (self.source_root, Path(self.metadata_project_root) if self.metadata_project_root else None) if r]
                for root in roots:
                    resolved_root = root.resolve()
                    candidate = (resolved_root / norm_doc).resolve()
                    if not candidate.is_relative_to(resolved_root):
                        continue
                    if candidate.is_file():
                        try:
                            text = candidate.read_bytes().decode("utf-8")
                        except (OSError, UnicodeDecodeError) as e:
                            raise ScipSourceError(f"cannot read source {candidate} to convert columns: {e}") from None
                        break
        if text is None:
            raise ScipSourceError(
                f"document {doc_path!r} uses position_encoding {self.position_encodings.get(doc_path)} "
                f"but its source text is unavailable, so columns cannot be converted to {self.column_unit}; "
                "pass source_root=<dir the index paths are relative to> to ScipIndex.load "
                "(or column_unit=None to get raw columns)"
            )
        lines = [ln[:-1] if ln.endswith("\r") else ln for ln in text.split("\n")]
        self._source_lines[doc_path] = lines
        return lines

    def _convert_occurrence(self, doc_path: str, occ: ScipOccurrence, src: str) -> ScipOccurrence:
        lines = self._lines_of(doc_path)
        dst = self.column_unit
        assert dst is not None
        try:
            sc = convert_column(lines[occ.start_line], occ.start_col, src, dst)
            ec = convert_column(lines[occ.end_line], occ.end_col, src, dst)
        except IndexError:
            raise ScipSourceError(
                f"document {doc_path!r}: occurrence of {occ.symbol!r} at line {occ.start_line + 1} lies "
                f"beyond the {len(lines)} lines of the source (stale index?)"
            ) from None
        except ScipFormatError as e:
            raise ScipFormatError(f"document {doc_path!r} line {occ.start_line + 1}: {e}") from None
        if sc == occ.start_col and ec == occ.end_col:
            return occ
        return ScipOccurrence(occ.symbol, occ.start_line, sc, occ.end_line, ec, occ.roles)

    def _line_index(self, doc_path: str) -> dict[int, list[ScipOccurrence]]:
        cached = self._line_cache.get(doc_path)
        if cached is not None:
            return cached
        src = self._needs_conversion(doc_path)
        by_line: dict[int, list[ScipOccurrence]] = defaultdict(list)
        for occ in self.documents[doc_path]:
            if src is not None:
                occ = self._convert_occurrence(doc_path, occ, src)
            by_line[occ.start_line].append(occ)
        result = dict(by_line)
        self._line_cache[doc_path] = result
        return result

    # ── lookups ───────────────────────────────────────────────────────────────

    def is_external_symbol(self, symbol: str) -> bool:
        if symbol.startswith("local "):
            return False
        return symbol not in self.definitions

    def resolve_doc_path(self, rel_path: str) -> str | None:
        """Matches a project-relative path against SCIP `Document.relative_path`.

        Handles indexes produced from a subdirectory (`--target-only app` -> `foo/bar.py`)
        as well as indexes produced from a parent directory (`backend-v2/app/foo/bar.py`).
        """
        norm = _normalize_doc_lookup(rel_path)
        if norm in self._doc_path_cache:
            return self._doc_path_cache[norm]
        if not _is_safe_relative_doc_path(norm):  # escapes or absolute: cannot name a project document
            self._doc_path_cache[norm] = None
            return None
        if norm in self.documents:
            self._doc_path_cache[norm] = norm
            return norm
        # Strip leading segments of `norm` (e.g. `app/a/b.py` -> `a/b.py`)
        parts = norm.split("/")
        for i in range(1, len(parts)):
            suffix = "/".join(parts[i:])
            if _is_safe_relative_doc_path(suffix) and suffix in self.documents:
                self._doc_path_cache[norm] = suffix
                return suffix
        # Match documents whose path ends with `/{norm}` (index built from repo parent)
        needle = f"/{norm}"
        for doc_path in self.documents:
            if doc_path.endswith(needle) and _is_safe_relative_doc_path(doc_path):
                self._doc_path_cache[norm] = doc_path
                return doc_path
        self._doc_path_cache[norm] = None
        return None

    def occurrences_on_line(self, rel_path: str, line_1based: int) -> list[ScipOccurrence]:
        doc = self.resolve_doc_path(rel_path)
        if doc is None:
            return []
        return self._line_index(doc).get(line_1based - 1, [])

    def occurrence_at(
        self,
        rel_path: str,
        line_1based: int,
        col_0based: int,
    ) -> ScipOccurrence | None:
        """Returns the narrowest SCIP occurrence covering `(line_1based, col_0based)`."""
        candidates = [
            occ
            for occ in self.occurrences_on_line(rel_path, line_1based)
            # a multi-line occurrence covers the rest of its first line
            if occ.start_col <= col_0based and (occ.is_multiline or col_0based < occ.end_col)
        ]
        if not candidates:
            return None
        # Prefer non-local and narrowest span (multi-line occurrences are the widest)
        candidates.sort(
            key=lambda o: (
                o.symbol.startswith("local "),
                o.is_multiline,
                0 if o.is_multiline else o.end_col - o.start_col,
            )
        )
        return candidates[0]

    def symbol_at(self, rel_path: str, line_1based: int, col_0based: int) -> str | None:
        occ = self.occurrence_at(rel_path, line_1based, col_0based)
        return occ.symbol if occ is not None else None

    def symbol_in_span(
        self,
        rel_path: str,
        line_1based: int,
        start_col: int,
        end_col: int,
        *,
        require_end_match: bool = True,
    ) -> str | None:
        """Returns the SCIP symbol for the rightmost token of `[start_col, end_col)` on `line_1based`.

        When `require_end_match` is True (default), requires `occ.end_col == end_col` so
        an unresolved method call (`self._cliente.post`) does not falsely return the
        receiver attribute (`self._cliente`). Multi-line occurrences never match a
        single-line span.
        """
        matches = [
            occ
            for occ in self.occurrences_on_line(rel_path, line_1based)
            if not occ.is_multiline and occ.start_col >= start_col and occ.end_col <= end_col
        ]
        if not matches:
            return None
        exact_end = [o for o in matches if o.end_col == end_col]
        if require_end_match and not exact_end:
            return None
        pool = exact_end if exact_end else matches
        pool.sort(key=lambda o: (o.end_col, not o.symbol.startswith("local ")))
        return pool[-1].symbol

    def definition_of(self, symbol: str) -> tuple[str, int] | None:
        return self.definitions.get(symbol)

    def implementations_of(self, symbol: str) -> list[str]:
        return sorted(self._implementations.get(symbol, set()))


def find_scip_index(project_root: str | Path, explicit: str | None = None) -> Path | None:
    """Locates an existing `index.scip` via explicit path, `$SIV_SCIP_INDEX`, or standard project paths."""
    if explicit:
        p = Path(explicit)
        return p if p.is_file() else None
    env_path = os.environ.get("SIV_SCIP_INDEX")
    if env_path:
        p = Path(env_path)
        if p.is_file():
            return p
    root = Path(project_root)
    for rel in (".siv/index.scip", "index.scip"):
        candidate = root / rel
        if candidate.is_file():
            return candidate
    return None
