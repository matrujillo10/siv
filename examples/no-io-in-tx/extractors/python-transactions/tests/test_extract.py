"""Unit tests for the python-transactions extractor (run: `python3 -m unittest discover -s tests`
from the extractor directory). They drive `src/extract.py` exactly like the host does."""

import json
import os
import subprocess
import sys
import tempfile
import unittest

EXTRACT = os.path.join(os.path.dirname(__file__), "..", "src", "extract.py")


def run(files: dict[str, str], options: dict | None = None):
    """Returns (exit code, stdout records, stderr) for a project made of `files`."""
    with tempfile.TemporaryDirectory() as root:
        paths = []
        for rel, text in files.items():
            path = os.path.join(root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
            paths.append(path)
        payload = {
            "project_root": root,
            "cache_scope": "per_target",
            "options": options or {},
            "targets": [{"scope_key": ".", "path": root, "files": sorted(paths)}],
        }
        proc = subprocess.run(
            [sys.executable, EXTRACT],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            check=False,
        )
        records = [json.loads(line) for line in proc.stdout.splitlines()]
        return proc.returncode, records, proc.stderr


def graph(records):
    kinds = {r["id"]: r["attrs"]["kind"] for r in records if r["kind"] == "entity"}
    edges = {(r["from"], r["to"]) for r in records if r["kind"] == "relation"}
    return kinds, edges


def reachable_io(records, scope_prefix):
    """I/O node ids reachable from tx scopes whose id starts with `scope_prefix`, without
    crossing a post-commit hook."""
    kinds, edges = graph(records)
    seen, todo, io = set(), [k for k in kinds if k.startswith(scope_prefix)], set()
    while todo:
        n = todo.pop()
        for a, b in edges:
            if a == n and b not in seen and kinds[b] != "post_commit_hook":
                seen.add(b)
                todo.append(b)
                if kinds[b] == "external_io":
                    io.add(b)
    return io


class ExtractorTests(unittest.TestCase):
    def test_sqlalchemy_forms_are_scopes(self):
        src = (
            "import requests\n"
            "def a(s):\n    with s.begin():\n        requests.get('u')\n"
            "def b(S):\n    with S.begin() as s:\n        requests.get('u')\n"
            "def c(engine):\n    with engine.begin() as conn:\n        requests.get('u')\n"
            "async def d(s):\n    async with s.begin():\n        requests.get('u')\n"
            "def e(Session):\n    with Session() as s, s.begin():\n        requests.get('u')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        kinds, _ = graph(recs)
        for fn in "abcde":
            self.assertEqual(reachable_io(recs, f"m.{fn}#tx"), {"io:.:requests.get"}, fn)
        self.assertEqual(sum(k == "tx_scope" for k in kinds.values()), 5)

    def test_django_atomic_forms_and_aliases(self):
        src = (
            "import requests as r\n"
            "from django.db import transaction as tx\n"
            "from django.db.transaction import atomic\n"
            "from httpx import get\n"
            "@tx.atomic\ndef a():\n    r.post('u')\n"
            "@atomic(using='x')\ndef b():\n    get('u')\n"
            "def c():\n    with tx.atomic():\n        r.get('u')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.a#tx"), {"io:.:requests.post"})
        self.assertEqual(reachable_io(recs, "m.b#tx"), {"io:.:httpx.get"})
        self.assertEqual(reachable_io(recs, "m.c#tx"), {"io:.:requests.get"})

    def test_io_outside_a_transaction_is_not_reachable_from_it(self):
        src = (
            "import requests\n"
            "def a(s):\n    with s.begin():\n        s.add(1)\n    requests.get('u')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.a#tx"), set())

    def test_post_commit_hook_cuts_the_path(self):
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def send():\n    requests.get('u')\n"
            "def a():\n    with transaction.atomic():\n"
            "        transaction.on_commit(send)\n"
            "        transaction.on_commit(lambda: send())\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        kinds, edges = graph(recs)
        hooks = [k for k, v in kinds.items() if v == "post_commit_hook"]
        self.assertEqual(len(hooks), 2)
        self.assertTrue(all((h, "m.send") in edges for h in hooks))
        self.assertEqual(reachable_io(recs, "m.a#tx"), set())

    def test_transitive_cross_module_and_self_methods(self):
        files = {
            "app/__init__.py": "",
            "app/infra.py": "import smtplib\ndef mail():\n    smtplib.SMTP('h')\n",
            "app/svc.py": (
                "from app import infra\n"
                "class Base:\n    def helper(self):\n        infra.mail()\n"
                "class Svc(Base):\n"
                "    def go(self, s):\n        with s.begin():\n            self.helper()\n"
            ),
        }
        code, recs, err = run(files)
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "app.svc.Svc.go#tx"), {"io:.:smtplib.SMTP"})

    def test_parameter_shadowing_an_import_is_not_resolved(self):
        src = (
            "import requests\n"
            "def a(s, requests):\n    with s.begin():\n        requests.get('u')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.a#tx"), set())

    def test_recursion_terminates(self):
        src = "def f(s):\n    with s.begin():\n        g()\ndef g():\n    f(None)\n"
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)

    def test_options_extend_defaults_and_can_disable_them(self):
        src = (
            "import requests, notifier, uow\n"
            "def a():\n    with uow.start():\n        notifier.push(1)\n        requests.get('u')\n"
        )
        opts = {"transaction_context_managers": ["uow.start"], "io_calls": ["notifier.push"]}
        _, recs, err = run({"m.py": src}, opts)
        self.assertEqual(reachable_io(recs, "m.a#tx"), {"io:.:notifier.push", "io:.:requests.get"})
        opts["use_default_io_calls"] = False
        _, recs, err = run({"m.py": src}, opts)
        self.assertEqual(reachable_io(recs, "m.a#tx"), {"io:.:notifier.push"})
        _, recs, _ = run({"m.py": src})  # no options: no scope recognised
        self.assertEqual(reachable_io(recs, "m.a#tx"), set())

    def test_source_roots_make_absolute_imports_resolve(self):
        files = {
            "src/pkg/io.py": "import requests\ndef call():\n    requests.get('u')\n",
            "src/pkg/svc.py": "from pkg import io\ndef a(s):\n    with s.begin():\n        io.call()\n",
        }
        _, recs, _ = run(files)
        self.assertEqual(reachable_io(recs, "src.pkg.svc.a#tx"), set())
        _, recs, _ = run(files, {"source_roots": ["src"]})
        self.assertEqual(reachable_io(recs, "pkg.svc.a#tx"), {"io:.:requests.get"})

    def test_invalid_input_fails_without_output(self):
        code, recs, err = run({"ok.py": "x = 1\n", "bad.py": "def f(:\n"})
        self.assertEqual(code, 1)
        self.assertEqual(recs, [])
        self.assertIn("error: bad.py:1:", err)
        code, recs, err = run({"ok.py": "x = 1\n"}, {"io_call": []})
        self.assertEqual((code, recs), (1, []))
        self.assertIn("unknown option(s) io_call", err)
        code, _, err = run({"ok.py": "x = 1\n"}, {"io_calls": "requests.*"})
        self.assertEqual(code, 1)
        self.assertIn("options.io_calls must be a list of non-empty strings", err)

    def test_output_is_deterministic(self):
        src = "import requests\ndef a(s):\n    with s.begin():\n        requests.get('u')\n"
        self.assertEqual(run({"m.py": src})[1], run({"m.py": src})[1])

    def test_callback_factory_runs_inside_the_transaction(self):
        # `on_commit(make_cb())`: make_cb() executes now; only the callback it returns is deferred
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def make_cb():\n    requests.post('u')\n    return lambda: None\n"
            "def f():\n    with transaction.atomic():\n        transaction.on_commit(make_cb())\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:requests.post"})

    def test_lambda_callback_defaults_run_now_but_the_body_is_deferred(self):
        src = (
            "import requests, httpx\nfrom django.db import transaction\n"
            "def f():\n    with transaction.atomic():\n"
            "        transaction.on_commit(lambda r=httpx.get('a'): requests.post('u'))\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:httpx.get"})

    def test_module_level_transaction_resolves_module_functions(self):
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def send():\n    requests.get('u')\n"
            "with transaction.atomic():\n    send()\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.<module>#tx"), {"io:.:requests.get"})

    def test_partial_of_a_factory_runs_the_factory_now(self):
        src = (
            "import requests\nfrom functools import partial\nfrom django.db import transaction\n"
            "def make_cb():\n    requests.get('u')\n    return print\n"
            "def f():\n    with transaction.atomic():\n"
            "        transaction.on_commit(partial(make_cb(), 1))\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:requests.get"})

    def test_positional_and_keyword_callbacks_are_deferred_alike(self):
        for call in (
            "transaction.on_commit(lambda r=httpx.get('a'): requests.post('u'))",
            "transaction.on_commit(func=lambda r=httpx.get('a'): requests.post('u'))",
        ):
            src = (
                "import requests, httpx\nfrom django.db import transaction\n"
                f"def f():\n    with transaction.atomic():\n        {call}\n"
            )
            code, recs, err = run({"m.py": src})
            self.assertEqual(code, 0, err)
            # the default runs now; the body runs after commit, through the hook
            self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:httpx.get"}, call)
            kinds, edges = graph(recs)
            hooks = [n for n, k in kinds.items() if k == "post_commit_hook"]
            self.assertEqual(len(hooks), 1, call)
            self.assertIn((hooks[0], "io:.:requests.post"), edges, call)

    def test_nested_def_defaults_and_decorators_run_in_the_enclosing_scope(self):
        src = (
            "import requests, httpx\nfrom django.db import transaction\n"
            "def f():\n    with transaction.atomic():\n"
            "        @httpx.get('d')\n"
            "        def inner(x=requests.get('u'), *, y=None):\n"
            "            requests.post('never called')\n"
            "        class C:\n            z = requests.head('class body')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(
            reachable_io(recs, "m.f#tx"),
            {"io:.:httpx.get", "io:.:requests.get", "io:.:requests.head"},
        )

    def test_io_patterns_match_injected_clients_and_imported_modules(self):
        src = (
            "import notifier\nfrom django.db import transaction\n"
            "def injected(notifier_client, notifier):\n"
            "    with transaction.atomic():\n        notifier.push()\n"
            "def imported():\n    with transaction.atomic():\n        notifier.push()\n"
            "def unrelated(client):\n    with transaction.atomic():\n        client.push()\n"
        )
        code, recs, err = run({"m.py": src}, {"io_calls": ["notifier.push"]})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.injected#tx"), {"io:.:notifier.push"})
        self.assertEqual(reachable_io(recs, "m.imported#tx"), {"io:.:notifier.push"})
        self.assertEqual(reachable_io(recs, "m.unrelated#tx"), set())

    def test_targets_are_analysed_independently(self):
        # The host re-extracts only dirty targets and replaces each target's facts as a unit, so
        # one target's facts must not depend on which other targets are in the payload.
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def f():\n    with transaction.atomic():\n        requests.get('u')\n"
        )
        with tempfile.TemporaryDirectory() as root:
            for t in ("a", "b"):
                os.makedirs(os.path.join(root, t))
                with open(os.path.join(root, t, f"m{t}.py"), "w", encoding="utf-8") as fh:
                    fh.write(src)

            def extract(keys):
                payload = {
                    "project_root": root,
                    "cache_scope": "per_target",
                    "options": {},
                    "targets": [
                        {
                            "scope_key": k,
                            "path": os.path.join(root, k),
                            "files": [os.path.join(root, k, f"m{k}.py")],
                        }
                        for k in keys
                    ],
                }
                proc = subprocess.run(
                    [sys.executable, EXTRACT], input=json.dumps(payload),
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                return sorted(proc.stdout.splitlines()[1:])

            both = extract(["a", "b"])
            self.assertEqual(both, sorted(extract(["a"]) + extract(["b"])))
            io_ids = sorted(json.loads(l)["id"] for l in both if '"external_io"' in l)
            self.assertEqual(io_ids, ["io:a:requests.get", "io:b:requests.get"])

    def test_is_partial_only_matches_functools_partial_or_bare_partial(self):
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def send():\n    requests.get('u')\n"
            "def send_partial(fn):\n    requests.post('u')\n    return lambda: None\n"
            "def f():\n    with transaction.atomic():\n"
            "        transaction.on_commit(send_partial(send))\n"
            "def g():\n    with transaction.atomic():\n"
            "        transaction.on_commit(partial(send))\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        kinds, edges = graph(recs)
        self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:requests.post"})
        f_hooks = [n for n, k in kinds.items() if k == "post_commit_hook" and n.startswith("m.f#hook")]
        self.assertEqual(len(f_hooks), 1)
        self.assertNotIn((f_hooks[0], "m.send"), edges)
        g_hooks = [n for n, k in kinds.items() if k == "post_commit_hook" and n.startswith("m.g#hook")]
        self.assertEqual(len(g_hooks), 1)
        self.assertIn((g_hooks[0], "m.send"), edges)

    def test_non_matching_import_does_not_fall_back_to_written_io_name(self):
        src = (
            "from myapp.fakes import requests\n"
            "def f(s):\n    with s.begin():\n        requests.post('u')\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.f#tx"), set())

    def test_lambda_params_do_not_shadow_enclosing_function_scope(self):
        src = (
            "import requests\n"
            "def send_event():\n    requests.get('u')\n"
            "def f(s):\n"
            "    cb = lambda send_event: send_event\n"
            "    with s.begin():\n"
            "        send_event()\n"
            "def g(s):\n"
            "    with s.begin():\n"
            "        return (lambda send_event: send_event())\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.f#tx"), {"io:.:requests.get"})
        self.assertEqual(reachable_io(recs, "m.g#tx"), set())

    def test_collect_funcs_descends_into_async_for_match_trystar_and_nested_classes(self):
        src = (
            "import requests\n"
            "async def driver(items):\n"
            "    async for _ in items:\n"
            "        def in_async_for(s):\n"
            "            with s.begin():\n"
            "                requests.get('async_for')\n"
            "def matcher(x):\n"
            "    match x:\n"
            "        case 1:\n"
            "            def in_match(s):\n"
            "                with s.begin():\n"
            "                    requests.post('match')\n"
            "class Outer:\n"
            "    class Inner:\n"
            "        def helper(self):\n"
            "            requests.put('nested')\n"
            "        def go(self, s):\n"
            "            with s.begin():\n"
            "                self.helper()\n"
            "def make_cls():\n"
            "    class Local:\n"
            "        def run(self, s):\n"
            "            with s.begin():\n"
            "                requests.delete('local_cls')\n"
        )
        if sys.version_info >= (3, 11):
            src += (
                "try:\n"
                "    pass\n"
                "except* ValueError:\n"
                "    def in_trystar(s):\n"
                "        with s.begin():\n"
                "            requests.head('trystar')\n"
            )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "m.driver.<locals>.in_async_for#tx"), {"io:.:requests.get"})
        self.assertEqual(reachable_io(recs, "m.matcher.<locals>.in_match#tx"), {"io:.:requests.post"})
        self.assertEqual(reachable_io(recs, "m.Outer.Inner.go#tx"), {"io:.:requests.put"})
        self.assertEqual(reachable_io(recs, "m.make_cls.<locals>.Local.run#tx"), {"io:.:requests.delete"})
        if sys.version_info >= (3, 11):
            self.assertEqual(reachable_io(recs, "m.in_trystar#tx"), {"io:.:requests.head"})

    def test_source_roots_strips_leading_dot_slash(self):
        files = {
            "src/pkg/io.py": "import requests\ndef call():\n    requests.get('u')\n",
            "src/pkg/svc.py": "from pkg import io\ndef a(s):\n    with s.begin():\n        io.call()\n",
        }
        code, recs, err = run(files, {"source_roots": ["./src"]})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "pkg.svc.a#tx"), {"io:.:requests.get"})
        hidden_files = {
            ".src/pkg/io.py": "import requests\ndef call():\n    requests.get('u')\n",
            ".src/pkg/svc.py": "from pkg import io\ndef a(s):\n    with s.begin():\n        io.call()\n",
        }
        code, recs, err = run(hidden_files, {"source_roots": ["./.src/"]})
        self.assertEqual(code, 0, err)
        self.assertEqual(reachable_io(recs, "pkg.svc.a#tx"), {"io:.:requests.get"})

    def test_multiple_on_commit_hooks_on_same_line_are_disambiguated(self):
        src = (
            "import requests\nfrom django.db import transaction\n"
            "def first():\n    requests.get('1')\n"
            "def second():\n    requests.post('2')\n"
            "def third():\n    requests.put('3')\n"
            "def f():\n"
            "    with transaction.atomic():\n"
            "        transaction.on_commit(first); transaction.on_commit(second); transaction.on_commit(third)\n"
        )
        code, recs, err = run({"m.py": src})
        self.assertEqual(code, 0, err)
        kinds, edges = graph(recs)
        hooks = sorted(n for n, k in kinds.items() if k == "post_commit_hook")
        self.assertEqual(hooks, ["m.f#hook@11", "m.f#hook@11.2", "m.f#hook@11.3"])
        self.assertIn(("m.f#hook@11", "m.first"), edges)
        self.assertIn(("m.f#hook@11.2", "m.second"), edges)
        self.assertIn(("m.f#hook@11.3", "m.third"), edges)


if __name__ == "__main__":
    unittest.main()
