# `python-transactions` extractor

Transaction scopes and an intra-project call graph for Python, using only the standard library (`ast`, Python >= 3.10). It reads exactly the files the host passes in `targets[].files` (payload v1) and never walks the file system itself.

## Facts (`schema.siv`)

One entity type, `py_tx.Callable`, and one relation, `calls`. The `kind` attribute says what a node is:

| `kind` | node | `calls` |
|---|---|---|
| `function` | a project function or method that is part of a call chain (`<module>.<Class>.<method>`) | what its body calls |
| `tx_scope` | one transaction scope (`<module>.<function>#tx@<line>`) | everything invoked inside it |
| `external_io` | an I/O primitive (`io:<target>:<dotted name>`, e.g. `io:app:requests.post`; one entity per target, so each target's cached facts are self-contained) | – |
| `post_commit_hook` | a call to a post-commit hook (`<function>#hook@<line>`) | the callback it registers |

`framework` is `sqlalchemy`, `django` or `configured` for scopes and empty otherwise. A decorated function (`@transaction.atomic`) yields a scope that calls the function; a `with` block yields a scope that calls what is lexically inside it. Module names are file paths relative to the project root (`app/orders.py` → `app.orders`).

## Recognised

- **SQLAlchemy:** `with <x>.begin():` and `.begin_nested()` on any receiver, also `async with`, `with Session.begin() as s`, `with engine.begin() as conn`, `with Session() as s, s.begin():`.
- **Django:** `@transaction.atomic`, `@atomic`, `@atomic(using=...)`, `with transaction.atomic():`, under any import alias.
- **Post-commit:** Django `transaction.on_commit` (and `connection.on_commit`); the callback may be a lambda, a function or method reference, or `functools.partial` of one. Work reached only through a hook is not "inside the transaction"; a callback factory (`on_commit(make_cb())`) runs inside it, and so do a lambda's default values and `partial`'s extra arguments.
- **I/O (defaults):** `requests`, `httpx`, `urllib.request`, `urllib3`, `http.client`, `aiohttp`, `boto3`, `smtplib`, `socket`, `subprocess`. Methods of locals created by such a call (`s3 = boto3.client(...); s3.put_object(...)`) are I/O too (`io:<target>:boto3.client.put_object`). Patterns you configure in `io_calls` also match calls on receivers of unknown type as written, so an injected `notifier.push()` (a parameter) counts when `io_calls = ["notifier.push"]`; the defaults do not, so a parameter named `requests` is not taken for the library.
- **Call graph:** module-level functions, imported names (aliases, relative imports, package re-exports), `Class.method`, `self`/`cls`/`super()` methods through project base classes, nested functions, `Class(...)` (→ `__init__`), and locals bound to a project-class constructor or annotated with a project class. It is a *may* analysis: every branch counts as executable.

## Options (`[extractors.python-transactions.options]` in `siv/runtime.toml`)

All optional; unknown keys or wrong types fail the run. Names are matched against the import-resolved dotted name and the name as written, with shell-style globs (`*` also matches dots).

| option | meaning |
|---|---|
| `transaction_context_managers` | extra callables used as `with X(...)` that open a transaction, e.g. `["uow.start", "*.unit_of_work"]` |
| `transaction_decorators` | extra decorators that run the whole function in a transaction |
| `io_calls` | extra I/O calls (added to the defaults), e.g. `["notifier.push", "boto3.client"]` |
| `use_default_io_calls` | `false` to drop the default I/O list |
| `post_commit_hooks` | extra hooks whose first argument (or `func=`/`callback=`/`fn=`) is run after the commit |
| `source_roots` | project-relative source directories stripped from module names (`["src"]`), so `import app.x` resolves for `src/app/x.py` |

```toml
[extractors.python-transactions]
targets = ["src"]
trusted = true

[extractors.python-transactions.options]
transaction_context_managers = ["uow.start"]
io_calls = ["notifier.push"]
post_commit_hooks = ["uow.after_commit"]
source_roots = ["src"]
```

Changing options re-extracts every scope (they are part of the cache key).

## Failure behaviour

Python that cannot be parsed fails the run: `error: <file>:<line>: cannot parse Python source: ...` on stderr, non-zero exit, no facts. It never emits partial facts as if complete.

## Known blind spots

Declared in `blind_spots` of [siv.extractor.toml](siv.extractor.toml). The main ones: transactions that are implicit or managed by a framework, calls through objects whose class is not statically known (`self.repo.save()`, return values), subclass overrides, functions passed as arguments (other than hook callbacks), I/O behind wrappers not listed in `io_calls`, and callees outside the configured targets. Point `targets` at the whole source tree rather than at single packages so cross-package calls resolve.

## Tests

`siv test-l2 extractors/python-transactions` (run on a copy) and `python3 -m unittest discover -s tests`.
