"""Unit tests for the zero-dependency `siv_scip.py` Protobuf reader."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import random

from siv_scip import (
    ROLE_DEFINITION,
    ROLE_READ_ACCESS,
    ScipFormatError,
    ScipIndex,
    ScipSourceError,
    _read_varint,
    _to_int32,
    convert_column,
    parse_scip_symbol,
)


def _varint(val: int) -> bytes:
    if val < 0:
        val += 1 << 32
    out = bytearray()
    while True:
        b = val & 0x7F
        val >>= 7
        if val:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _ld(fnum: int, payload: bytes) -> bytes:
    return _varint((fnum << 3) | 2) + _varint(len(payload)) + payload


def _vi(fnum: int, val: int) -> bytes:
    return _varint((fnum << 3) | 0) + _varint(val)


def _encode_occ(symbol: str, rng: list[int], roles: int) -> bytes:
    packed = b"".join(_varint(x) for x in rng)
    return _ld(1, packed) + _ld(2, symbol.encode()) + _vi(3, roles)


def _encode_rel(symbol: str, *, is_impl: bool = False) -> bytes:
    out = _ld(1, symbol.encode())
    if is_impl:
        out += _vi(3, 1)
    return out


def _encode_sym(symbol: str, rels: list[bytes] | None = None) -> bytes:
    out = _ld(1, symbol.encode())
    for r in rels or []:
        out += _ld(4, r)
    return out


def _encode_doc(
    rel_path: str,
    occs: list[bytes],
    syms: list[bytes],
    *,
    encoding: int | None = None,
    text: str | None = None,
) -> bytes:
    out = _ld(1, rel_path.encode())
    for o in occs:
        out += _ld(2, o)
    for s in syms:
        out += _ld(3, s)
    if text is not None:
        out += _ld(5, text.encode())
    if encoding is not None:
        out += _vi(6, encoding)
    return out


class TestSivScip(unittest.TestCase):
    def test_parse_scip_symbol(self) -> None:
        s = parse_scip_symbol(
            "scip-python python kairos 0.1.0 `app.plataforma.infra.esquemas`/Correo#enviar()."
        )
        self.assertEqual(s.package, "kairos")
        self.assertEqual(s.module, "app.plataforma.infra.esquemas")
        self.assertEqual(s.owner_type, "Correo")
        self.assertEqual(s.name, "enviar")
        self.assertFalse(s.is_local)
        self.assertFalse(s.is_param)
        self.assertEqual(s.canonical_id(), "app.plataforma.infra.esquemas.Correo.enviar")

        p = parse_scip_symbol(
            "scip-python python kairos 0.1.0 `app.avisos`/Bandeja#_prog().(tx)"
        )
        self.assertTrue(p.is_param)
        self.assertEqual(p.name, "tx")

        loc = parse_scip_symbol("local 42")
        self.assertTrue(loc.is_local)

    def test_load_scip_index_and_queries(self) -> None:
        iface = "scip-python python demo 0.1.0 `ports`/Correo#enviar()."
        impl = "scip-python python demo 0.1.0 `adapters`/CorreoResend#enviar()."
        ext = "scip-python python httpx 0.28.0 `httpx._client`/AsyncClient#post()."

        doc1 = _encode_doc(
            "ports.py",
            [_encode_occ(iface, [4, 14, 20], ROLE_DEFINITION)],
            [_encode_sym(iface)],
        )
        doc2 = _encode_doc(
            "adapters.py",
            [
                _encode_occ(impl, [8, 14, 20], ROLE_DEFINITION),
                _encode_occ(ext, [9, 22, 26], ROLE_READ_ACCESS),
            ],
            [_encode_sym(impl, [_encode_rel(iface, is_impl=True)])],
        )
        index_bytes = _ld(2, doc1) + _ld(2, doc2)

        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "index.scip"
            p.write_bytes(index_bytes)
            idx = ScipIndex.load(p)

        self.assertEqual(idx.definition_of(iface), ("ports.py", 5))
        self.assertEqual(idx.implementations_of(iface), [impl])
        self.assertFalse(idx.is_external_symbol(iface))
        self.assertTrue(idx.is_external_symbol(ext))
        # Path suffix normalization (`app/adapters.py` -> `adapters.py`)
        self.assertEqual(idx.symbol_in_span("app/adapters.py", 10, 8, 26), ext)
        # Unmatched end_col does not falsely return earlier span
        self.assertIsNone(idx.symbol_in_span("app/adapters.py", 10, 8, 30))


ENC_UTF8, ENC_UTF16, ENC_UTF32 = 1, 2, 3
SYM = "scip-python python demo 0.1.0 `m`/f()."


def _index(*docs: bytes, metadata: bytes = b"") -> bytes:
    return (_ld(1, metadata) if metadata else b"") + b"".join(_ld(2, d) for d in docs)


class TestVarintAndBounds(unittest.TestCase):
    def test_varint_values(self) -> None:
        for v in (0, 1, 127, 128, 300, 16383, 16384, 2**31 - 1, 2**32 - 1, 2**63, 2**64 - 1):
            enc = _varint(v) if v < 2**32 else self._big(v)
            self.assertEqual(_read_varint(enc, 0, len(enc)), (v, len(enc)), v)

    @staticmethod
    def _big(v: int) -> bytes:
        out = bytearray()
        while True:
            b = v & 0x7F
            v >>= 7
            if v:
                out.append(b | 0x80)
            else:
                out.append(b)
                return bytes(out)

    def test_negative_int32_uses_ten_byte_varint(self) -> None:
        enc = self._big((1 << 64) - 5)  # protobuf encodes int32 -5 sign-extended to 10 bytes
        self.assertEqual(len(enc), 10)
        value, pos = _read_varint(enc, 0, len(enc))
        self.assertEqual((_to_int32(value), pos), (-5, 10))

    def test_varint_truncated(self) -> None:
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            _read_varint(b"\x80\x80", 0, 2)
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            _read_varint(b"", 0, 0)
        # a varint may not read past the end of its enclosing message even if more bytes follow
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            _read_varint(b"\x80\x01", 0, 1)

    def test_varint_too_long(self) -> None:
        with self.assertRaisesRegex(ScipFormatError, "longer than 10 bytes"):
            _read_varint(b"\xff" * 11 + b"\x01", 0, 12)

    def test_truncated_top_level_tag_and_length(self) -> None:
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            ScipIndex.loads(b"\x12")  # tag for Document, length missing
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            ScipIndex.loads(b"\x12\x05abc")  # claims 5 bytes, only 3 follow

    def test_inner_length_cannot_overrun_enclosing_message(self) -> None:
        # Occurrence says its symbol is 50 bytes long, but the occurrence message is shorter, even
        # though plenty of bytes follow in the surrounding buffer.
        occ = _ld(1, _varint(1) + _varint(2) + _varint(3)) + b"\x12\x32" + b"x" * 10
        doc = _ld(1, b"a.py") + _ld(2, occ) + _ld(1, b"b" * 200)
        with self.assertRaisesRegex(ScipFormatError, "truncated"):
            ScipIndex.loads(_ld(2, doc))

    def test_truncated_fixed_width_and_bad_wire_type(self) -> None:
        with self.assertRaises(ScipFormatError):
            ScipIndex.loads(b"\x39\x00\x00")  # field 7 wire type 1 (fixed64) with 2 bytes
        with self.assertRaises(ScipFormatError):
            ScipIndex.loads(b"\x3d\x00")  # field 7 wire type 5 (fixed32) with 1 byte
        with self.assertRaisesRegex(ScipFormatError, "wire type 3"):
            ScipIndex.loads(b"\x0b")  # start-group
        # unknown but well-formed fields are skipped
        ScipIndex.loads(_vi(9, 5) + b"\x39" + b"\x00" * 8 + b"\x3d" + b"\x00" * 4 + _ld(10, b"zz"))

    def test_invalid_utf8_string(self) -> None:
        doc = _ld(1, b"\xff\xfe.py")
        with self.assertRaisesRegex(ScipFormatError, "UTF-8"):
            ScipIndex.loads(_ld(2, doc))

    def test_occurrence_range_must_have_3_or_4_ints(self) -> None:
        for rng in ([], [1], [1, 2], [1, 2, 3, 4, 5]):
            occ = _ld(1, b"".join(_varint(x) for x in rng)) + _ld(2, SYM.encode())
            with self.subTest(range=rng):
                with self.assertRaisesRegex(ScipFormatError, "expected 3 or 4"):
                    ScipIndex.loads(_index(_encode_doc("a.py", [occ], [])))

    def test_occurrence_range_must_be_sane(self) -> None:
        for rng in ([-1, 0, 1], [0, -1, 1], [3, 0, 2, 0], [1, 5, 1, 2]):
            occ = _encode_occ(SYM, rng, 0)
            with self.subTest(range=rng):
                with self.assertRaisesRegex(ScipFormatError, "invalid range"):
                    ScipIndex.loads(_index(_encode_doc("a.py", [occ], [])))

    def test_unknown_position_encoding_rejected(self) -> None:
        with self.assertRaisesRegex(ScipFormatError, "position_encoding 9"):
            ScipIndex.loads(_index(_encode_doc("a.py", [], [], encoding=9)))

    def test_every_truncation_and_corruption_raises_only_scip_format_error(self) -> None:
        data = _index(
            _encode_doc(
                "a.py",
                [_encode_occ(SYM, [1, 2, 5], ROLE_DEFINITION), _encode_occ(SYM, [2, 0, 3, 4], 0)],
                [_encode_sym(SYM, [_encode_rel(SYM, is_impl=True)])],
                encoding=ENC_UTF8,
                text="x\ny\n",
            ),
            metadata=_ld(3, b"file:///tmp/p"),
        )
        for cut in range(len(data) + 1):
            try:
                ScipIndex.loads(data[:cut])
            except ScipFormatError:
                pass  # clear error: fine; success at a message boundary: also fine
        rnd = random.Random(1234)
        for _ in range(3000):
            mutated = bytearray(data)
            for _ in range(rnd.randrange(1, 4)):
                mutated[rnd.randrange(len(mutated))] = rnd.randrange(256)
            try:
                ScipIndex.loads(bytes(mutated), column_unit=None)
            except ScipFormatError:
                pass

    def test_load_from_file_still_works(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "i.scip"
            p.write_bytes(_index(_encode_doc("a.py", [_encode_occ(SYM, [0, 0, 1], ROLE_DEFINITION)], [])))
            self.assertEqual(ScipIndex.load(p).definition_of(SYM), ("a.py", 1))
            p.write_bytes(p.read_bytes()[:-2])
            with self.assertRaises(ScipFormatError):
                ScipIndex.load(p)


class TestPathResolution(unittest.TestCase):
    def setUp(self) -> None:
        self.idx = ScipIndex.loads(
            _index(
                _encode_doc(".github/scripts/run.py", [_encode_occ(SYM, [0, 0, 1], 0)], []),
                _encode_doc("github/scripts/run.py", [], []),
                _encode_doc("x.py", [], []),
                _encode_doc("sub/y.py", [], []),
                _encode_doc("backend/app/z.py", [], []),
                _encode_doc("win\\dir\\w.py", [], []),
            )
        )

    def test_leading_dot_of_hidden_directory_is_preserved(self) -> None:
        # `lstrip("./")` used to turn `.github/...` into `github/...` and match the wrong document
        self.assertEqual(self.idx.resolve_doc_path(".github/scripts/run.py"), ".github/scripts/run.py")
        self.assertEqual(self.idx.resolve_doc_path("./.github/scripts/run.py"), ".github/scripts/run.py")
        self.assertEqual(self.idx.resolve_doc_path("github/scripts/run.py"), "github/scripts/run.py")

    def test_dot_slash_and_backslashes(self) -> None:
        self.assertEqual(self.idx.resolve_doc_path("./x.py"), "x.py")
        self.assertEqual(self.idx.resolve_doc_path("././x.py"), "x.py")
        self.assertEqual(self.idx.resolve_doc_path(".\\sub\\y.py"), "sub/y.py")
        self.assertEqual(self.idx.resolve_doc_path("win/dir/w.py"), "win/dir/w.py")  # stored path normalized

    def test_does_not_strip_arbitrary_leading_dots_or_slashes(self) -> None:
        self.assertIsNone(self.idx.resolve_doc_path("../x.py"))
        self.assertIsNone(self.idx.resolve_doc_path("a/../x.py"))
        self.assertIsNone(self.idx.resolve_doc_path(".x.py"))

    def test_suffix_matching(self) -> None:
        self.assertEqual(self.idx.resolve_doc_path("app/z.py"), "backend/app/z.py")  # index built from parent
        self.assertEqual(self.idx.resolve_doc_path("pkg/sub/y.py"), "sub/y.py")  # index built from subdir
        self.assertIsNone(self.idx.resolve_doc_path("nope.py"))

    def test_rejects_traversal_and_absolute_paths_even_when_indexed(self) -> None:
        malicious = ScipIndex.loads(
            _index(
                _encode_doc("../secret.txt", [_encode_occ(SYM, [0, 0, 1], 0)], []),
                _encode_doc("foo/../bar.py", [], []),
                _encode_doc("/etc/passwd", [], []),
                _encode_doc("C:/Windows/win.ini", [], []),
            )
        )
        for path in (
            "../secret.txt",
            "a/../secret.txt",
            "/etc/passwd",
            "etc/passwd",
            "bar.py",
            "C:/Windows/win.ini",
            "Windows/win.ini",
        ):
            with self.subTest(path=path):
                self.assertIsNone(malicious.resolve_doc_path(path))

    def test_lines_of_refuses_traversal_absolute_and_symlink_escape(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "project"
            root.mkdir()
            secret = Path(tmp) / "secret.txt"
            secret.write_text("TOP SECRET\n", encoding="utf-8")
            escape_link = root / "link.py"
            escape_link.symlink_to(secret)
            idx = ScipIndex.loads(
                _index(
                    _encode_doc("../secret.txt", [], [], encoding=ENC_UTF16),
                    _encode_doc(str(secret), [], [], encoding=ENC_UTF16),
                    _encode_doc("link.py", [], [], encoding=ENC_UTF16),
                ),
                source_root=root,
            )
            for doc_path in ("../secret.txt", str(secret), "/etc/passwd", "link.py"):
                with self.subTest(doc_path=doc_path):
                    with self.assertRaises(ScipSourceError):
                        idx._lines_of(doc_path)


class TestConvertColumn(unittest.TestCase):
    LINE = 's = "é😀"; foo()'

    def units(self) -> dict[str, int]:
        cp = self.LINE.index("foo")
        head = self.LINE[:cp]
        return {
            "utf32": cp,
            "utf16": len(head.encode("utf-16-le")) // 2,
            "utf8": len(head.encode("utf-8")),
        }

    def test_all_pairs(self) -> None:
        u = self.units()
        self.assertEqual(u, {"utf32": 10, "utf16": 11, "utf8": 14})
        for src, sv in u.items():
            for dst, dv in u.items():
                with self.subTest(src=src, dst=dst):
                    self.assertEqual(convert_column(self.LINE, sv, src, dst), dv)

    def test_ascii_and_zero_are_identity(self) -> None:
        self.assertEqual(convert_column("abc = 1", 4, "utf16", "utf8"), 4)
        self.assertEqual(convert_column(self.LINE, 0, "utf16", "utf8"), 0)

    def test_end_of_line_and_beyond(self) -> None:
        n8 = len(self.LINE.encode())
        n16 = len(self.LINE.encode("utf-16-le")) // 2
        self.assertEqual(convert_column(self.LINE, n16, "utf16", "utf8"), n8)
        self.assertEqual(convert_column(self.LINE, n16 + 2, "utf16", "utf8"), n8 + 2)

    def test_column_inside_a_character_is_an_error(self) -> None:
        u16_inside_emoji = self.units()["utf16"] - len("foo; ") - 2 + 1  # between the surrogates
        line = 's = "é😀"; foo()'
        inside = len('s = "é'.encode("utf-16-le")) // 2 + 1
        with self.assertRaisesRegex(ScipFormatError, "inside a character"):
            convert_column(line, inside, "utf16", "utf8")
        with self.assertRaises(ScipFormatError):
            convert_column(line, len('s = "'.encode()) + 1, "utf8", "utf16")  # inside 2-byte é
        self.assertGreater(u16_inside_emoji, 0)


class TestPositionEncoding(unittest.TestCase):
    LINE = 's = "é😀"; foo()'
    SOURCE = "first\n" + LINE + "\nlast\n"  # the call is on 0-based line 1

    def _doc(self, encoding: int | None, **kw) -> bytes:
        cp = self.LINE.index("foo")
        head = self.LINE[:cp]
        start = {
            None: cp,
            ENC_UTF8: len(head.encode()),
            ENC_UTF16: len(head.encode("utf-16-le")) // 2,
            ENC_UTF32: cp,
        }[encoding]
        width = 3
        occ = _encode_occ(SYM, [1, start, start + width], ROLE_READ_ACCESS)
        return _encode_doc("m.py", [occ], [], encoding=encoding, **kw)

    def utf8_span(self) -> tuple[int, int]:
        s = len(self.LINE[: self.LINE.index("foo")].encode())
        return s, s + 3

    def test_each_encoding_yields_utf8_columns_with_embedded_text(self) -> None:
        s, e = self.utf8_span()
        for enc in (ENC_UTF8, ENC_UTF16, ENC_UTF32):
            with self.subTest(encoding=enc):
                idx = ScipIndex.loads(_index(self._doc(enc, text=self.SOURCE)))
                (occ,) = idx.occurrences_on_line("m.py", 2)
                self.assertEqual((occ.start_col, occ.end_col), (s, e))
                self.assertEqual(idx.symbol_in_span("m.py", 2, s, e), SYM)
                self.assertEqual(idx.symbol_at("m.py", 2, s + 1), SYM)
                self.assertIsNone(idx.symbol_at("m.py", 2, e))

    def test_position_encodings_are_exposed(self) -> None:
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF16, text=self.SOURCE)))
        self.assertEqual(idx.position_encodings["m.py"], "utf16")
        idx = ScipIndex.loads(_index(self._doc(None, text=self.SOURCE)))
        self.assertEqual(idx.position_encodings["m.py"], "unspecified")

    def test_utf8_documents_need_no_source(self) -> None:
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF8)))  # no text, no source_root: no conversion needed
        s, e = self.utf8_span()
        self.assertEqual(idx.symbol_in_span("m.py", 2, s, e), SYM)

    def test_unspecified_encoding_is_taken_as_utf8(self) -> None:
        idx = ScipIndex.loads(_index(self._doc(None)))
        (occ,) = idx.occurrences_on_line("m.py", 2)
        cp = self.LINE.index("foo")
        self.assertEqual(occ.start_col, cp)  # raw column preserved, documented assumption

    def test_source_root_and_metadata_project_root(self) -> None:
        s, e = self.utf8_span()
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "m.py").write_text(self.SOURCE, encoding="utf-8")
            data = _index(self._doc(ENC_UTF16))
            idx = ScipIndex.loads(data, source_root=tmp)
            self.assertEqual(idx.symbol_in_span("m.py", 2, s, e), SYM)
            # SCIP Metadata.project_root (file:// URI) is the fallback source root
            meta = _ld(3, Path(tmp).as_uri().encode())
            idx = ScipIndex.loads(_index(self._doc(ENC_UTF16), metadata=meta))
            self.assertEqual(idx.symbol_in_span("m.py", 2, s, e), SYM)

    def test_missing_source_is_an_error_not_wrong_columns(self) -> None:
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF16)))
        with self.assertRaisesRegex(ScipSourceError, "source text is unavailable"):
            idx.occurrences_on_line("m.py", 2)
        with tempfile.TemporaryDirectory() as tmp:
            idx = ScipIndex.loads(_index(self._doc(ENC_UTF16)), source_root=tmp)  # file absent
            with self.assertRaises(ScipSourceError):
                idx.occurrences_on_line("m.py", 2)

    def test_raw_columns_when_conversion_disabled(self) -> None:
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF16)), column_unit=None)
        (occ,) = idx.occurrences_on_line("m.py", 2)
        self.assertEqual(occ.start_col, len(self.LINE[: self.LINE.index("foo")].encode("utf-16-le")) // 2)

    def test_other_target_units(self) -> None:
        cp = self.LINE.index("foo")
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF8, text=self.SOURCE)), column_unit="utf32")
        self.assertEqual(idx.occurrences_on_line("m.py", 2)[0].start_col, cp)
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF32, text=self.SOURCE)), column_unit="utf16")
        self.assertEqual(
            idx.occurrences_on_line("m.py", 2)[0].start_col,
            len(self.LINE[:cp].encode("utf-16-le")) // 2,
        )
        with self.assertRaises(ValueError):
            ScipIndex(column_unit="ebcdic")

    def test_crlf_source_and_stale_index(self) -> None:
        s, e = self.utf8_span()
        crlf = self.SOURCE.replace("\n", "\r\n")
        idx = ScipIndex.loads(_index(self._doc(ENC_UTF16, text=crlf)))
        self.assertEqual(idx.symbol_in_span("m.py", 2, s, e), SYM)
        stale = ScipIndex.loads(_index(self._doc(ENC_UTF16, text="only one line")))
        with self.assertRaisesRegex(ScipSourceError, "beyond"):
            stale.occurrences_on_line("m.py", 2)

    def test_invalid_column_in_index_is_a_format_error(self) -> None:
        inside_emoji = len('s = "é'.encode("utf-16-le")) // 2 + 1
        occ = _encode_occ(SYM, [1, inside_emoji, inside_emoji + 1], 0)
        data = _index(_encode_doc("m.py", [occ], [], encoding=ENC_UTF16, text=self.SOURCE))
        with self.assertRaisesRegex(ScipFormatError, "inside a character"):
            ScipIndex.loads(data).occurrences_on_line("m.py", 2)


class TestIndexSemantics(unittest.TestCase):
    def test_multiline_occurrence_does_not_use_end_col_of_other_line(self) -> None:
        big = "scip-python python demo 0.1.0 `m`/Big#"
        small = "scip-python python demo 0.1.0 `m`/small()."
        data = _index(
            _encode_doc(
                "m.py",
                [
                    _encode_occ(big, [0, 4, 3, 2], ROLE_DEFINITION),  # spans lines 1-4, end_col 2 < start_col
                    _encode_occ(small, [0, 10, 14], ROLE_READ_ACCESS),
                ],
                [],
            )
        )
        idx = ScipIndex.loads(data)
        self.assertEqual(idx.symbol_at("m.py", 1, 6), big)  # covered by the multi-line span
        self.assertEqual(idx.symbol_at("m.py", 1, 11), small)  # narrowest wins
        self.assertIsNone(idx.symbol_at("m.py", 1, 2))
        self.assertIsNone(idx.symbol_in_span("m.py", 1, 4, 2 + 100))  # never matches single-line spans
        self.assertEqual(idx.symbol_in_span("m.py", 1, 10, 14), small)

    def test_repeated_document_paths_are_merged(self) -> None:
        a = "scip-python python demo 0.1.0 `m`/a()."
        b = "scip-python python demo 0.1.0 `m`/b()."
        data = _index(
            _encode_doc("m.py", [_encode_occ(a, [0, 0, 1], ROLE_DEFINITION)], []),
            _encode_doc("m.py", [_encode_occ(b, [1, 0, 1], ROLE_DEFINITION)], []),
        )
        idx = ScipIndex.loads(data)
        self.assertEqual(idx.definition_of(a), ("m.py", 1))
        self.assertEqual(idx.definition_of(b), ("m.py", 2))
        clash = _index(
            _encode_doc("m.py", [], [], encoding=ENC_UTF8), _encode_doc("m.py", [], [], encoding=ENC_UTF16)
        )
        with self.assertRaisesRegex(ScipFormatError, "different position encodings"):
            ScipIndex.loads(clash)

    def test_external_symbols_and_implementations(self) -> None:
        iface = "scip-python python demo 0.1.0 `p`/Port#run()."
        impl = "scip-python python demo 0.1.0 `a`/Adapter#run()."
        data = _ld(3, _encode_sym(impl, [_encode_rel(iface, is_impl=True)])) + _index(
            _encode_doc("p.py", [_encode_occ(iface, [0, 0, 3], ROLE_DEFINITION)], [])
        )
        idx = ScipIndex.loads(data)
        self.assertEqual(idx.implementations_of(iface), [impl])
        self.assertTrue(idx.is_external_symbol(impl))

    def test_duplicate_symbol_info_merges_and_deduplicates_relationships(self) -> None:
        iface1 = "scip-python python demo 0.1.0 `p`/PortA#run()."
        iface2 = "scip-python python demo 0.1.0 `p`/PortB#run()."
        impl = "scip-python python demo 0.1.0 `a`/Adapter#run()."
        rel1 = _encode_rel(iface1, is_impl=True)
        rel2 = _encode_rel(iface2, is_impl=True)
        data = _index(
            _encode_doc("a.py", [], [_encode_sym(impl, [rel1, rel1])], text="first\n"),
            _encode_doc("a.py", [], [_encode_sym(impl, [rel1, rel2])], text="second\n"),
        ) + _ld(3, _encode_sym(impl, [rel2]))
        idx = ScipIndex.loads(data)
        self.assertEqual(
            [r.symbol for r in idx.symbols[impl].relationships],
            [iface1, iface2],
        )
        self.assertEqual(idx.implementations_of(iface1), [impl])
        self.assertEqual(idx.implementations_of(iface2), [impl])
        self.assertEqual(idx._doc_text["a.py"], "first\n")


if __name__ == "__main__":
    unittest.main()
