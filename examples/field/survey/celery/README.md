# A test imports the Celery task that the worker misses

The API queued `save_sdk_sleep`. The task existed, and its
[test](https://github.com/the-momentum/open-wearables/blob/210a7f127fe026dd0cd1ea7f746dbf5553cd821c/backend/tests/tasks/test_save_sdk_sleep_task.py#L7)
imported the defining module. A fresh worker loaded the tasks package.
Its initializer had no import path to that module.

[Open Wearables #2228](https://github.com/the-momentum/open-wearables/pull/2228)
added the missing import, updated `__all__` and tested registration in a fresh
interpreter. The maintainers found and fixed the bug upstream. This SIV
exercise replays their change after the fact.

## Start offline

Review the [extractor](extractor/extract.py) and use the
[source CLI](../../README.md#select-the-source-cli), Python 3.12 and Z3.
Run from the SIV repository root. The static checks never import the app
and need no Celery installation.

```sh
siv --project examples/field/survey/celery test --integration
```

Both fixtures should pass their expectations.

- [Export only](siv/integration/export.toml) lists a task in `__all__`.
  A test imports it, but startup does not reach the test. Expect the exact
  `orders.py#label` finding.
- [Two hops](siv/integration/import.toml) reaches the same task via
  `__init__.py → shipping.py → orders.py`. Expect a pass. Requiring a
  direct import would reject that valid arrangement.

The [binder](siv/binder.siv) maps module imports and task definitions.
The [rule](policy/rules/task_imported.siv) starts with every **task** and
asks whether an entry can reach its owner. Starting with the imported
modules instead would skip precisely the missing task.

## Replay the real change

```sh
python3 examples/field/survey/history.py worker
```

The [runner](../history.py) downloads the two pinned archives to a temporary
directory. It checks the selected file paths and bytes against the
[recorded inputs](../history.json), certifies the packages and compares the
first run, repeat run and uncached result. The command exits 0 only when both
snapshots reproduce the expected outcomes.

| Revision | Selected Python files | Tasks | Findings |
|---|---:|---:|---|
| `210a7f1`, first parent | 33 | 34 | 1 at `save_sdk_sleep_task.py:15` |
| `d193e8d`, merge | 33 | 34 | 0 |

Only `__init__.py` changed in the selection. In separate copies of the
parent, adding just the `__all__` entry still failed. Adding just the
import passed. Python evaluates the task decorator when the module loads.

## Check registration independently

With Celery installed (tested with 5.7.0), run the [small registry experiment](registry.py).
It uses a fresh interpreter for every case, a synthetic package and an
in-memory broker. It never executes upstream code or sends a message.

```sh
python3 examples/field/survey/celery/registry.py
```

The registry is missing `shop.label` on a clean import and with only
`__all__`. Import the task as a test would, and the registry contains it
even with the broken initializer. This is why test order matters.

## Check the assumption first

The [selection](case.py) is one task package. Its `__init__.py` is the
entry. We recognize top-level functions decorated with `shared_task`
imported from Celery and follow explicit, module-level relative imports
such as `from .orders import label` within the selection. A task can also
live in the entry itself. Missing or ambiguous named modules stop extraction.

Other entry points, absolute or dynamic imports, `from . import name`,
conditional registration and custom decorators require a different model.
A path cannot prove the import succeeds or the worker consumes the queue.
Keep a runtime registry check for the actual worker configuration.
