#!/usr/bin/env python3
"""`python-transactions`: transaction scopes and an intra-project call graph for Python.

A generic, dependency-free extractor (stdlib `ast` only, Python >= 3.10). It reads the files the
host lists in `targets[].files` (payload v1) and emits `py_tx.Callable` entities and
`py_tx.Callable.calls` relations (see `schema.siv`):

* `kind = "function"`: a project function or method that is part of a call chain;
* `kind = "tx_scope"`: one database transaction scope. It `calls` everything invoked inside it
  (lexically inside a `with` block, or the whole function for a decorator scope);
* `kind = "external_io"`: an I/O primitive from `options.io_calls` (defaults: requests, httpx,
  urllib.request, aiohttp, boto3, smtplib, socket, subprocess, ...);
* `kind = "post_commit_hook"`: a call such as `transaction.on_commit(cb)`; the callback is run
  after the transaction, so the hook node (not the transaction scope) calls the callback.

Transaction scopes recognised: SQLAlchemy `with <x>.begin():` / `.begin_nested()` (also
`async with`, and `with Session() as s, s.begin():`), Django `@transaction.atomic` /
`@atomic` / `with transaction.atomic():`, and anything configured through
`options.transaction_context_managers` / `options.transaction_decorators`.

The analysis is syntactic and conservative about *what it reports*: every limitation that can
hide a call is listed in `blind_spots` of `siv.extractor.toml`. Input it cannot parse fails the
run (`ExtractionError` with `file:line`); it never emits partial facts.
"""

from __future__ import annotations

import ast
import io
import sys
from dataclasses import dataclass, field
from fnmatch import fnmatchcase

from siv_extractor import (
    ExtractionError,
    ExtractorContext,
    PayloadError,
    read_payload,
    run_extractor,
)

RELATION = "py_tx.Callable.calls"
ENTITY = "py_tx.Callable"

DEFAULT_IO_CALLS = (
    "requests.*",
    "httpx.*",
    "urllib.request.*",
    "urllib3.*",
    "http.client.*",
    "aiohttp.*",
    "boto3.*",
    "smtplib.*",
    "socket.*",
    "subprocess.*",
)
DJANGO_ATOMIC = "django.db.transaction.atomic"
DEFAULT_TX_DECORATORS = (DJANGO_ATOMIC,)
DEFAULT_TX_CONTEXT_MANAGERS = (DJANGO_ATOMIC,)
DEFAULT_POST_COMMIT_HOOKS = (
    "django.db.transaction.on_commit",
    "django.db.connection.on_commit",
)
SQLALCHEMY_TX_METHODS = ("begin", "begin_nested")
CALLBACK_KEYWORDS = ("func", "callback", "fn")

OPTION_KEYS = (
    "io_calls",
    "use_default_io_calls",
    "transaction_context_managers",
    "transaction_decorators",
    "post_commit_hooks",
    "source_roots",
)


# --------------------------------------------------------------------------------------------
# Options
# --------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Options:
    io_calls: tuple[str, ...]
    # Only the patterns the project configured (options.io_calls): matched against calls on
    # receivers of unknown type, e.g. an injected `notifier.push()`. Defaults are not, so a
    # parameter that happens to be named `requests` is not taken for the library.
    explicit_io_calls: tuple[str, ...]
    tx_context_managers: tuple[str, ...]
    tx_decorators: tuple[str, ...]
    post_commit_hooks: tuple[str, ...]
    source_roots: tuple[str, ...]


def _string_list(opts: dict, key: str) -> tuple[str, ...]:
    value = opts.get(key, [])
    if not isinstance(value, list) or not all(isinstance(v, str) and v for v in value):
        raise ExtractionError(f"options.{key} must be a list of non-empty strings")
    return tuple(value)


def _normalize_source_root(raw: str) -> str:
    norm = raw.replace("\\", "/").strip("/")
    while norm.startswith("./"):
        norm = norm.removeprefix("./").lstrip("/")
    return "" if norm == "." else norm


def parse_options(raw: dict) -> Options:
    unknown = sorted(set(raw) - set(OPTION_KEYS))
    if unknown:
        raise ExtractionError(
            f"unknown option(s) {', '.join(unknown)}; supported: {', '.join(OPTION_KEYS)}"
        )
    use_defaults = raw.get("use_default_io_calls", True)
    if not isinstance(use_defaults, bool):
        raise ExtractionError("options.use_default_io_calls must be a boolean")
    explicit_io_calls = _string_list(raw, "io_calls")
    io_calls = (DEFAULT_IO_CALLS if use_defaults else ()) + explicit_io_calls
    roots = tuple(_normalize_source_root(r) for r in _string_list(raw, "source_roots"))
    return Options(
        io_calls=io_calls,
        explicit_io_calls=explicit_io_calls,
        tx_context_managers=DEFAULT_TX_CONTEXT_MANAGERS
        + _string_list(raw, "transaction_context_managers"),
        tx_decorators=DEFAULT_TX_DECORATORS + _string_list(raw, "transaction_decorators"),
        post_commit_hooks=DEFAULT_POST_COMMIT_HOOKS + _string_list(raw, "post_commit_hooks"),
        source_roots=roots,
    )


def first_match(patterns: tuple[str, ...], names: list[str]) -> str | None:
    """Returns the first candidate name matched by any glob (`*` also matches dots)."""
    for name in names:
        for pat in patterns:
            if fnmatchcase(name, pat):
                return name
    return None


# --------------------------------------------------------------------------------------------
# Program model
# --------------------------------------------------------------------------------------------


@dataclass(eq=False)
class FuncDef:
    module: "Module"
    qualname: str
    node: ast.FunctionDef | ast.AsyncFunctionDef
    owner: "ClassDef | None"
    parent: "FuncDef | None"
    nested: dict[str, "FuncDef"] = field(default_factory=dict)

    @property
    def node_id(self) -> str:
        return f"{self.module.name}.{self.qualname}"


@dataclass(eq=False)
class ClassDef:
    module: "Module"
    name: str
    node: ast.ClassDef
    methods: dict[str, FuncDef] = field(default_factory=dict)


@dataclass(eq=False)
class Module:
    name: str
    rel: str
    is_package: bool
    tree: ast.Module
    imports: dict[str, str] = field(default_factory=dict)
    funcs: dict[str, FuncDef] = field(default_factory=dict)
    classes: dict[str, ClassDef] = field(default_factory=dict)
    all_funcs: list[FuncDef] = field(default_factory=list)

    @property
    def package(self) -> str:
        if self.is_package:
            return self.name
        return self.name.rpartition(".")[0]


def module_name(rel: str, source_roots: tuple[str, ...]) -> tuple[str, bool]:
    path = rel
    for root in sorted(source_roots, key=len, reverse=True):
        if root and path.startswith(root + "/"):
            path = path[len(root) + 1 :]
            break
    if path.endswith(".py"):
        path = path[:-3]
    is_package = path.endswith("/__init__") or path == "__init__"
    if is_package:
        path = path[: -len("__init__")].rstrip("/")
    return path.replace("/", "."), is_package


def dotted(node: ast.AST) -> str | None:
    parts: list[str] = []
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if isinstance(node, ast.Name):
        parts.append(node.id)
        return ".".join(reversed(parts))
    return None


def iter_scope(nodes):
    """Yields every node of a scope body without entering nested defs or classes (the def/class
    nodes themselves are yielded so callers can see their names)."""
    stack = list(reversed(list(nodes)))
    while stack:
        node = stack.pop()
        yield node
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        stack.extend(reversed(list(ast.iter_child_nodes(node))))


def collect_imports(nodes, module: Module) -> dict[str, str]:
    imports: dict[str, str] = {}
    for node in iter_scope(nodes):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.asname:
                    imports[alias.asname] = alias.name
                else:
                    top = alias.name.split(".")[0]
                    imports[top] = top
        elif isinstance(node, ast.ImportFrom):
            if node.level:
                base_parts = module.package.split(".") if module.package else []
                drop = node.level - 1
                if drop > len(base_parts):
                    continue
                base = ".".join(base_parts[: len(base_parts) - drop])
            else:
                base = ""
            mod = ".".join(p for p in (base, node.module or "") if p)
            for alias in node.names:
                if alias.name == "*":
                    continue
                imports[alias.asname or alias.name] = ".".join(
                    p for p in (mod, alias.name) if p
                )
    return imports


def is_def(node) -> bool:
    return isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))


_TRY_STAR_TYPE = getattr(ast, "TryStar", None)
_CONTAINER_STMTS = (
    ast.If,
    ast.Try,
    *((_TRY_STAR_TYPE,) if _TRY_STAR_TYPE is not None else ()),
    ast.With,
    ast.AsyncWith,
    ast.For,
    ast.AsyncFor,
    ast.While,
)


def _lambda_param_names(node: ast.Lambda) -> set[str]:
    args = node.args
    return {
        a.arg
        for a in (*args.posonlyargs, *args.args, *args.kwonlyargs, args.vararg, args.kwarg)
        if a is not None
    }


def collect_funcs(
    body, module: Module, owner: ClassDef | None, parent: FuncDef | None, prefix: str
) -> dict[str, FuncDef]:
    """Collects defs of one scope body, including those under compound statements and nested classes."""
    found: dict[str, FuncDef] = {}
    stack = list(reversed(list(body)))
    while stack:
        node = stack.pop()
        if is_def(node):
            qual = f"{prefix}{node.name}"
            fd = FuncDef(module, qual, node, owner, parent)
            found[node.name] = fd
            module.all_funcs.append(fd)
            fd.nested = collect_funcs(
                node.body, module, None, fd, f"{qual}.<locals>."
            )
        elif isinstance(node, ast.ClassDef):
            class_qual = f"{prefix}{node.name}"
            cd = ClassDef(module, class_qual, node)
            if parent is None and owner is None:
                module.classes[node.name] = cd
            cd.methods = collect_funcs(node.body, module, cd, parent, f"{class_qual}.")
        elif isinstance(node, _CONTAINER_STMTS):
            for fld in ("body", "orelse", "finalbody", "handlers"):
                for child in reversed(getattr(node, fld, []) or []):
                    if isinstance(child, ast.ExceptHandler):
                        stack.extend(reversed(child.body))
                    else:
                        stack.append(child)
        elif isinstance(node, ast.Match):
            for case in reversed(node.cases):
                stack.extend(reversed(case.body))
    return found


# --------------------------------------------------------------------------------------------
# Analysis
# --------------------------------------------------------------------------------------------


@dataclass
class NodeInfo:
    kind: str
    name: str
    module: str
    framework: str
    file: str
    line: int


class Program:
    def __init__(self, options: Options, scope_key: str = "") -> None:
        self.options = options
        # I/O primitives are shared by every caller in the target, so their entity ids carry the
        # target's scope key: each independently cached scope owns its own I/O entities.
        self.scope_key = scope_key
        self.modules: dict[str, Module] = {}
        self.nodes: dict[str, NodeInfo] = {}
        self.edges: dict[tuple[str, str], tuple[str, int]] = {}

    # -- building ---------------------------------------------------------------------------

    def add_module(self, rel: str, tree: ast.Module) -> None:
        name, is_package = module_name(rel, self.options.source_roots)
        if name in self.modules:
            raise ExtractionError(
                f"module '{name}' is defined by both {self.modules[name].rel} and {rel}; "
                "set options.source_roots so module names are unique",
                file=rel,
            )
        mod = Module(name, rel, is_package, tree)
        mod.imports = collect_imports(tree.body, mod)
        top = collect_funcs(tree.body, mod, None, None, "")
        mod.funcs = top
        self.modules[name] = mod

    # -- symbol lookup ----------------------------------------------------------------------

    def lookup(self, dotted_name: str, depth: int = 0):
        """Resolves a module-qualified dotted name to a project FuncDef or ClassDef."""
        if depth > 8:
            return None
        parts = dotted_name.split(".")
        for i in range(len(parts), 0, -1):
            mod = self.modules.get(".".join(parts[:i]))
            if mod is not None:
                return self._lookup_in(mod, parts[i:], depth)
        return None

    def _lookup_in(self, mod: Module, rest: list[str], depth: int):
        if not rest:
            return None
        head = rest[0]
        if len(rest) == 1 and head in mod.funcs:
            return mod.funcs[head]
        if head in mod.classes:
            cls = mod.classes[head]
            if len(rest) == 1:
                return cls
            if len(rest) == 2:
                return self.find_method(cls, rest[1])
            return None
        if head in mod.imports:  # re-export, e.g. `from .impl import send` in a package
            target = ".".join([mod.imports[head], *rest[1:]])
            return self.lookup(target, depth + 1)
        return None

    def class_bases(self, cls: ClassDef) -> list[ClassDef]:
        out: list[ClassDef] = []
        for base in cls.node.bases:
            name = dotted(base)
            if name is None:
                continue
            first, _, rest = name.partition(".")
            if first in cls.module.classes and not rest:
                found = cls.module.classes[first]
            else:
                qualified = cls.module.imports.get(first)
                target = ".".join(p for p in (qualified or first, rest) if p)
                found = self.lookup(target)
            if isinstance(found, ClassDef):
                out.append(found)
        return out

    def find_method(self, cls: ClassDef, name: str, _seen=None) -> FuncDef | None:
        seen = _seen if _seen is not None else set()
        if id(cls) in seen:
            return None
        seen.add(id(cls))
        if name in cls.methods:
            return cls.methods[name]
        for base in self.class_bases(cls):
            hit = self.find_method(base, name, seen)
            if hit is not None:
                return hit
        return None

    # -- graph recording --------------------------------------------------------------------

    def register(self, node_id: str, info: NodeInfo) -> None:
        existing = self.nodes.get(node_id)
        if existing is None or (info.file, info.line) < (existing.file, existing.line):
            self.nodes[node_id] = info

    def func_node(self, fd: FuncDef) -> str:
        self.register(
            fd.node_id,
            NodeInfo(
                "function", fd.qualname, fd.module.name, "", fd.module.rel, fd.node.lineno
            ),
        )
        return fd.node_id

    def io_node(self, name: str, file: str, line: int) -> str:
        node_id = f"io:{self.scope_key}:{name}"
        self.register(
            node_id,
            NodeInfo("external_io", name, name.split(".")[0], "", file, line),
        )
        return node_id

    def edge(self, src: str, dst: str, file: str, line: int) -> None:
        if src == dst:
            return
        key = (src, dst)
        site = (file, line)
        if key not in self.edges or site < self.edges[key]:
            self.edges[key] = site

    def analyse(self) -> None:
        for name in sorted(self.modules):
            mod = self.modules[name]
            FunctionScan(self, mod, None).run(mod.tree.body)
            for fd in mod.all_funcs:
                FunctionScan(self, mod, fd).run(fd.node.body)

    def emit(self, ctx: ExtractorContext) -> None:
        for node_id, info in sorted(self.nodes.items()):
            ctx.entity(
                id=node_id,
                type=ENTITY,
                attrs={
                    "name": info.name,
                    "module": info.module,
                    "kind": info.kind,
                    "framework": info.framework,
                },
                source_file=info.file,
                line=info.line,
            )
        for (src, dst), (file, line) in sorted(self.edges.items()):
            ctx.relation(name=RELATION, from_id=src, to_id=dst, source_file=file, line=line)


@dataclass
class Scope:
    node_id: str


def func_decorator_scope(program: Program, fd: FuncDef) -> tuple[str, int] | None:
    """Returns (framework, line) when a decorator makes the whole function a transaction."""
    opts = program.options
    for dec in fd.node.decorator_list:
        target = dec.func if isinstance(dec, ast.Call) else dec
        written = dotted(target)
        if written is None:
            continue
        names = candidate_names(written, fd.module.imports, {})
        if first_match((DJANGO_ATOMIC,), names):
            return "django", dec.lineno
        if first_match(opts.tx_decorators, names):
            return "configured", dec.lineno
    return None


def candidate_names(written: str, imports: dict[str, str], local_imports: dict[str, str]) -> list[str]:
    """Names to match patterns against: the import-resolved dotted name if bound, else as written."""
    first, _, rest = written.partition(".")
    target = local_imports.get(first) or imports.get(first)
    if target is not None:
        return [".".join(p for p in (target, rest) if p)]
    return [written]


class FunctionScan:
    """Scans one function body (or a module body) for calls and transaction scopes."""

    def __init__(self, program: Program, module: Module, fd: FuncDef | None) -> None:
        self.p = program
        self.module = module
        self.fd = fd
        self.active: list[Scope] = []
        self.local_imports: dict[str, str] = {}
        self.locals: set[str] = set()
        self.lambda_params: set[str] = set()
        self.var_types: dict[str, tuple[str, object] | None] = {}
        self.base_id = f"{module.name}.{fd.qualname}" if fd else f"{module.name}.<module>"
        self.qualname = fd.qualname if fd else "<module>"

    # -- setup ------------------------------------------------------------------------------

    def run(self, body) -> None:
        body = list(body)
        self.prepare(body)
        if self.fd is not None:
            deco = func_decorator_scope(self.p, self.fd)
            if deco is not None:
                framework, line = deco
                scope = self.make_scope(framework, line)
                self.p.edge(
                    scope.node_id, self.p.func_node(self.fd), self.module.rel, line
                )
        for stmt in body:
            self.visit(stmt)

    def prepare(self, body) -> None:
        self.local_imports = collect_imports(body, self.module)
        if self.fd is not None:
            args = self.fd.node.args
            for a in (*args.posonlyargs, *args.args, *args.kwonlyargs, args.vararg, args.kwarg):
                if a is not None:
                    self.locals.add(a.arg)
        for node in iter_scope(body):
            if isinstance(node, ast.Name) and isinstance(node.ctx, (ast.Store, ast.Del)):
                self.locals.add(node.id)
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                self.locals.add(node.name)
            elif isinstance(node, ast.ExceptHandler) and node.name:
                self.locals.add(node.name)
        self.locals.update(self.local_imports)

        # Local variable types: a variable has a type only if *every* binding agrees on it.
        entries: dict[str, list] = {}
        handled: set[int] = set()

        def add(name: str, t) -> None:
            entries.setdefault(name, []).append(t)

        if self.fd is not None:
            args = self.fd.node.args
            all_args = [*args.posonlyargs, *args.args, *args.kwonlyargs]
            first = all_args[0].arg if all_args else None
            is_static = any(dotted(d) == "staticmethod" for d in self.fd.node.decorator_list)
            for a in (*all_args, args.vararg, args.kwarg):
                if a is None:
                    continue
                t = None
                if self.fd.owner is not None and a.arg == first and not is_static:
                    t = ("class", self.fd.owner)
                elif a.annotation is not None:
                    t = self.type_of_annotation(a.annotation)
                add(a.arg, t)
        for node in iter_scope(body):
            if isinstance(node, ast.Assign):
                for tgt in node.targets:
                    if isinstance(tgt, ast.Name):
                        handled.add(id(tgt))
                        isc = isinstance(node.value, ast.Call)
                        add(tgt.id, self.type_of_call(node.value) if isc else None)
            elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                handled.add(id(node.target))
                t = self.type_of_annotation(node.annotation)
                if t is None and isinstance(node.value, ast.Call):
                    t = self.type_of_call(node.value)
                add(node.target.id, t)
            elif isinstance(node, (ast.With, ast.AsyncWith)):
                for item in node.items:
                    if isinstance(item.optional_vars, ast.Name):
                        handled.add(id(item.optional_vars))
                        isc = isinstance(item.context_expr, ast.Call)
                        add(
                            item.optional_vars.id,
                            self.type_of_call(item.context_expr) if isc else None,
                        )
        for node in iter_scope(body):
            if (
                isinstance(node, ast.Name)
                and isinstance(node.ctx, ast.Store)
                and id(node) not in handled
            ):
                add(node.id, None)
        for name, types in entries.items():
            same = all(t == types[0] for t in types)
            self.var_types[name] = types[0] if same else None

    # -- name resolution --------------------------------------------------------------------

    def names_for(self, written: str) -> list[str]:
        return candidate_names(written, self.module.imports, self.local_imports)

    def type_of_ref(self, written: str):
        names = self.names_for(written)
        io = first_match(self.p.options.io_calls, names)
        if io is not None:
            return ("io", io)
        found = self.resolve_symbol(written)
        if isinstance(found, ClassDef):
            return ("class", found)
        return None

    def type_of_call(self, call: ast.Call):
        written = dotted(call.func)
        return self.type_of_ref(written) if written else None

    def type_of_annotation(self, ann: ast.expr):
        if isinstance(ann, ast.Constant) and isinstance(ann.value, str):
            try:
                ann = ast.parse(ann.value, mode="eval").body
            except SyntaxError:
                return None
        written = dotted(ann)
        return self.type_of_ref(written) if written else None

    def resolve_symbol(self, written: str):
        """Resolves `written` (a dotted name as it appears in this scope) to a project symbol."""
        first, _, rest = written.partition(".")
        if first in self.lambda_params:
            return None
        # nested defs of this and enclosing functions
        fd = self.fd
        while fd is not None:
            if first in fd.nested and not rest:
                return fd.nested[first]
            fd = fd.parent
        # Inside a function, a parameter or local binding shadows module-level names. At module
        # level the module's own defs are among `self.locals` and must still resolve.
        if self.fd is not None and first in self.locals and first not in self.local_imports:
            return None
        mod = self.module
        if first in mod.funcs and not rest:
            return mod.funcs[first]
        if first in mod.classes:
            cls = mod.classes[first]
            if not rest:
                return cls
            if "." not in rest:
                return self.p.find_method(cls, rest)
            return None
        target = self.local_imports.get(first) or mod.imports.get(first)
        if target is not None:
            return self.p.lookup(".".join(p for p in (target, rest) if p))
        return None

    def resolve_ref(self, expr: ast.expr, file: str, line: int) -> list[str]:
        """Node ids of the project function / I/O primitive a call to `expr` would reach."""
        # super().method()
        if (
            isinstance(expr, ast.Attribute)
            and isinstance(expr.value, ast.Call)
            and isinstance(expr.value.func, ast.Name)
            and expr.value.func.id == "super"
            and self.fd is not None
            and self.fd.owner is not None
        ):
            for base in self.p.class_bases(self.fd.owner):
                hit = self.p.find_method(base, expr.attr)
                if hit is not None:
                    return [self.p.func_node(hit)]
            return []
        # `Class(...).method()`: the receiver is a fresh instance of a project class
        if isinstance(expr, ast.Attribute) and isinstance(expr.value, ast.Call):
            vt = self.type_of_call(expr.value)
            if vt is not None and vt[0] == "class":
                hit = self.p.find_method(vt[1], expr.attr)  # type: ignore[arg-type]
                return [self.p.func_node(hit)] if hit else []
            return []
        written = dotted(expr)
        if written is None:
            return []
        first, _, rest = written.partition(".")
        if first in self.lambda_params:
            io = first_match(self.p.options.explicit_io_calls, [written])
            return [self.p.io_node(io, file, line)] if io is not None else []
        if first in self.var_types:  # a local variable / parameter / self
            vt = self.var_types[first]
            if vt is None or not rest or "." in rest:
                # Unknown receiver (e.g. an injected client): only an explicitly configured I/O
                # pattern matching the call as written can still identify it.
                io = first_match(self.p.options.explicit_io_calls, [written])
                return [self.p.io_node(io, file, line)] if io is not None else []
            kind, val = vt
            if kind == "io":
                return [self.p.io_node(f"{val}.{rest}", file, line)]
            hit = self.p.find_method(val, rest)  # type: ignore[arg-type]
            return [self.p.func_node(hit)] if hit else []
        io = first_match(self.p.options.io_calls, self.names_for(written))
        if io is not None:
            return [self.p.io_node(io, file, line)]
        found = self.resolve_symbol(written)
        if isinstance(found, FuncDef):
            return [self.p.func_node(found)]
        if isinstance(found, ClassDef):
            init = self.p.find_method(found, "__init__")
            return [self.p.func_node(init)] if init else []
        return []

    # -- visiting ---------------------------------------------------------------------------

    def owners(self) -> list[str]:
        out = [s.node_id for s in self.active]
        if self.fd is not None:
            out.append(self.p.func_node(self.fd))
        return out

    def record(self, targets: list[str], file: str, line: int) -> None:
        if not targets:
            return
        for owner in self.owners():
            for t in targets:
                self.p.edge(owner, t, file, line)

    def make_scope(self, framework: str, line: int) -> Scope:
        node_id = f"{self.base_id}#tx@{line}"
        n = 2
        while node_id in self.p.nodes:
            node_id = f"{self.base_id}#tx@{line}.{n}"
            n += 1
        name = f"{self.qualname} ({framework} transaction, line {line})"
        self.p.register(
            node_id,
            NodeInfo("tx_scope", name, self.module.name, framework, self.module.rel, line),
        )
        return Scope(node_id)

    def make_hook(self, hook: str, line: int) -> str:
        hook_id = f"{self.base_id}#hook@{line}"
        n = 2
        while hook_id in self.p.nodes:
            hook_id = f"{self.base_id}#hook@{line}.{n}"
            n += 1
        self.p.register(
            hook_id, NodeInfo("post_commit_hook", hook, self.module.name, "", self.module.rel, line)
        )
        return hook_id

    def opener_framework(self, expr: ast.expr) -> str | None:
        opts = self.p.options
        target = expr.func if isinstance(expr, ast.Call) else expr
        written = dotted(target)
        if written is not None:
            names = self.names_for(written)
            if first_match((DJANGO_ATOMIC,), names):
                return "django"
            if first_match(opts.tx_context_managers, names):
                return "configured"
        if (
            isinstance(expr, ast.Call)
            and isinstance(expr.func, ast.Attribute)
            and expr.func.attr in SQLALCHEMY_TX_METHODS
        ):
            return "sqlalchemy"
        return None

    def visit(self, node: ast.AST) -> None:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            # The body is scanned separately; decorators and defaults run here, now.
            for expr in [*node.decorator_list, *node.args.defaults, *node.args.kw_defaults]:
                if expr is not None:
                    self.visit(expr)
            return
        if isinstance(node, ast.ClassDef):
            # A class body runs when the class statement does (methods only get defined).
            for expr in [*node.decorator_list, *node.bases, *(k.value for k in node.keywords)]:
                self.visit(expr)
            for stmt in node.body:
                self.visit(stmt)
            return
        if isinstance(node, ast.Lambda):
            for default in [*node.args.defaults, *node.args.kw_defaults]:
                if default is not None:
                    self.visit(default)
            prev = self.lambda_params
            self.lambda_params = prev | _lambda_param_names(node)
            try:
                self.visit(node.body)
            finally:
                self.lambda_params = prev
            return
        if isinstance(node, (ast.With, ast.AsyncWith)):
            self.visit_with(node)
        elif isinstance(node, ast.Call):
            self.visit_call(node)
        else:
            for child in ast.iter_child_nodes(node):
                self.visit(child)

    def visit_with(self, node) -> None:
        pushed = 0
        for item in node.items:
            self.visit(item.context_expr)
            if item.optional_vars is not None:
                self.visit(item.optional_vars)
            framework = self.opener_framework(item.context_expr)
            if framework is not None:
                scope = self.make_scope(framework, item.context_expr.lineno)
                self.active.append(scope)
                pushed += 1
        for stmt in node.body:
            self.visit(stmt)
        for _ in range(pushed):
            self.active.pop()

    def visit_call(self, call: ast.Call) -> None:
        file, line = self.module.rel, call.lineno
        written = dotted(call.func)
        hook = None
        if written is not None:
            hook = first_match(self.p.options.post_commit_hooks, self.names_for(written))
        callback = None
        if hook is not None:
            callback = self.callback_of(call)
            hook_id = self.make_hook(hook, line)
            self.record([hook_id], file, line)
            if callback is not None:
                for target in self.callback_targets(callback, file, line):
                    self.p.edge(hook_id, target, file, line)
                self.visit_eager_callable(callback)
        else:
            self.record(self.resolve_ref(call.func, file, line), file, line)
        # The callback (positional or keyword) was handled above: only its deferred part is cut.
        self.visit(call.func)
        for arg in call.args:
            if arg is not callback:
                self.visit(arg)
        for kw in call.keywords:
            if kw.value is not callback:
                self.visit(kw.value)

    def visit_eager_callable(self, expr: ast.expr) -> None:
        """Visits what evaluating a post-commit callback expression runs *now*; calling the
        resulting callable is deferred (edges from the hook, see `callback_targets`)."""
        if isinstance(expr, ast.Lambda):
            for default in [*expr.args.defaults, *expr.args.kw_defaults]:
                if default is not None:
                    self.visit(default)
        elif isinstance(expr, ast.Call) and self.is_partial(expr):
            # partial(f, *args): `f` and the bound arguments are evaluated now
            self.visit(expr.func)
            self.visit_eager_callable(expr.args[0])
            for extra in [*expr.args[1:], *(k.value for k in expr.keywords)]:
                self.visit(extra)
        elif isinstance(expr, ast.Attribute):
            self.visit(expr.value)  # the receiver is evaluated now (`make().send`)
        else:
            # a callback factory call (`make_cb()`) or any other expression runs now
            self.visit(expr)

    def callback_of(self, call: ast.Call) -> ast.expr | None:
        if call.args:
            return call.args[0]
        for kw in call.keywords:
            if kw.arg in CALLBACK_KEYWORDS:
                return kw.value
        return None

    def is_partial(self, call: ast.Call) -> bool:
        written = dotted(call.func)
        return bool(
            written
            and call.args
            and any(n in ("functools.partial", "partial") for n in self.names_for(written))
        )

    def _collect_lambda_calls(self, node: ast.AST, file: str, out: list[str]) -> None:
        if isinstance(node, ast.Lambda):
            for default in [*node.args.defaults, *node.args.kw_defaults]:
                if default is not None:
                    self._collect_lambda_calls(default, file, out)
            prev = self.lambda_params
            self.lambda_params = prev | _lambda_param_names(node)
            try:
                self._collect_lambda_calls(node.body, file, out)
            finally:
                self.lambda_params = prev
            return
        if isinstance(node, ast.Call):
            out.extend(self.resolve_ref(node.func, file, node.lineno))
        for child in ast.iter_child_nodes(node):
            self._collect_lambda_calls(child, file, out)

    def callback_targets(self, cb: ast.expr, file: str, line: int) -> list[str]:
        if isinstance(cb, ast.Lambda):
            out: list[str] = []
            prev = self.lambda_params
            self.lambda_params = prev | _lambda_param_names(cb)
            try:
                self._collect_lambda_calls(cb.body, file, out)
            finally:
                self.lambda_params = prev
            return out
        if isinstance(cb, ast.Call):
            if self.is_partial(cb):
                return self.callback_targets(cb.args[0], file, line)
            return []  # a factory's returned callback is not followed (blind spot)
        return self.resolve_ref(cb, file, line)


# --------------------------------------------------------------------------------------------
# Entry point
# --------------------------------------------------------------------------------------------


def main() -> int:
    raw = sys.stdin.read()
    # One Program per target: the host re-extracts only dirty targets and replaces each target's
    # facts as a unit, so a target's facts must never depend on which other targets are in the
    # payload. Calls into another target are therefore not resolved (declared blind spot).
    programs: list[Program] = []
    remaining: list[int] = []
    owners: dict[str, list[int]] = {}
    try:
        payload = read_payload(io.StringIO(raw))
    except PayloadError:
        payload = None  # `run_extractor` below reports the malformed payload
    if payload is not None:
        try:
            options = parse_options(payload.options)
        except ExtractionError as exc:
            print(f"error: {exc.message}", file=sys.stderr)
            return 1
        for i, target in enumerate(payload.targets):
            programs.append(Program(options, target.scope_key))
            files = set(target.files)
            remaining.append(len(files))
            for f in files:
                owners.setdefault(f, []).append(i)

    def handle_file(ctx: ExtractorContext, abs_path: str, rel_path: str) -> None:
        tree = None
        if abs_path.endswith(".py"):
            try:
                with open(abs_path, "rb") as fh:
                    tree = ast.parse(fh.read(), filename=rel_path)
            except SyntaxError as exc:
                raise ExtractionError(
                    f"cannot parse Python source: {exc.msg}", file=rel_path, line=exc.lineno
                ) from exc
            except (ValueError, OSError) as exc:
                raise ExtractionError(f"cannot read Python source: {exc}", file=rel_path) from exc
        for i in owners.get(abs_path, []):
            if tree is not None:
                programs[i].add_module(rel_path, tree)
            remaining[i] -= 1
            if remaining[i] == 0:  # every file of the target parsed: analyse it once
                programs[i].analyse()
                programs[i].emit(ctx)

    return run_extractor(handle_file, stream=io.StringIO(raw))


if __name__ == "__main__":
    sys.exit(main())
