# The email waits for commit. The purchase doesn’t.

The [checkout function](app/checkout.py) looks like it defers the
whole operation. To build `partial(email_label, buy_label(parcel.pk))`,
Python must first call [`buy_label`](app/carrier.py). By the time
Django registers the callback, the carrier has already seen the request.

## Trace both versions

Use [this checkout’s CLI](../../field/README.md#select-the-source-cli),
Python 3.10+ and Z3 from the repository root. Review the
[extractor](../extractors/python-transactions/src/extract.py) before running it.
The static check reads the two modules without importing Django or contacting
the carrier. Run the commands separately.

```sh
siv --project examples/no-io-in-tx/shipping run
```

Expect exit 1. The [rule](../rules/no_io_in_tx.siv) starts at the transaction
on `app/checkout.py:8`. Two paths reach I/O without crossing the
[binder’s post-commit boundary](siv/binder.siv).

| Path from `ship` | HTTP operation | Reported target |
|---|---|---|
| `buy_label` in `carrier.py:6` | Send the purchase request | `urlopen` |
| `buy_label` in `carrier.py:7` | Read its response | `urlopen.read` |

Both findings describe one purchase. To [fix it](fixed/checkout.py),
bind the parcel ID and move the purchase into `dispatch`.

```python
def dispatch(parcel_id):
    email_label(buy_label(parcel_id))
```

Register `partial(dispatch, parcel.pk)`. The callback now owns both I/O
operations. Compare the versions with the same policy and extractor.

```sh
python3 examples/no-io-in-tx/shipping/check.py
```

Expect exit 0. The [driver](check.py) asserts the exact transaction, targets
and source location. It tests the repair with and without the cache and
restores the original at the end. It works in a temporary copy.

### Could a broken extractor give the same pass?

Yes. If the extractor lost the callback edge, the rule would see no
path to the HTTP client. Counting two transaction/I/O pairs would
still be possible. The driver also checks a control on the **fixed code**.

| Check on the repaired function at line 12 | Findings |
|---|---:|
| `forbid tx.reaches(io, via: calls, avoiding: AsyncBoundary)` | 0 |
| `forbid tx.reaches(io, via: calls)` | 2 |
| Restore the original policy | 0 |

The middle check deliberately follows the callback into `dispatch`. Its
expected failure identifies both HTTP targets. This distinguishes a
deferred path from a missing path. The broader check exists only in the
temporary copy.

## Observe a rollback

As a separate check, [observe.py](observe.py) imports the two checkout
functions. It uses real Django transactions, an in-memory SQLite table
and a replacement for `urlopen` that records each request. It makes no
network calls. Run in a disposable Python environment with Django 5.2
(tested with 5.2.20).

```sh
python3 examples/no-io-in-tx/shipping/observe.py
```

The script opens an outer transaction, calls `ship` and either rolls back
or commits. A callback registered inside `ship` must wait for that outer
commit. Each row below is an assertion in the script.

| Version | Outer transaction | Rows left | Purchase | Email |
|---|---|---:|---|---|
| Original | Rollback | 0 | Inside transaction | None |
| Fixed | Rollback | 0 | None | None |
| Original | Commit | 1 | Inside transaction | After commit |
| Fixed | Commit | 1 | After commit | After commit |

The [extractor](../extractors/python-transactions/README.md) recognizes
specific transaction, callback and I/O patterns. Inspect its blind spots
before using it with another framework. This example uses one database
connection. It does not guarantee delivery after commit. A process can exit
before the callback runs. Durable handoff and idempotent retries need their
own design.
