# Defer an S3 upload until after commit

Checkout writes an audit object to S3. If the database rolls back, the object can
remain. A slow upload can also keep a database connection busy. The checkout
fixture follows `begin()` → `finalize()` → `audit()` → `upload()` → `put_object()`.
Here you'll check the same upload helper in a smaller Django project, defer the
call and verify that the extractor still sees both operations.

[Build](#1-build-the-cli) · [Find the bug](#2-find-the-bug) · [Fix it](#3-defer-the-upload) · [Check coverage](#4-check-the-evidence) · [Verify the rule](#5-check-the-rule-with-z3) · [Eager callback arguments](#when-a-callback-argument-runs-before-commit) · [Inventory sync](#move-an-external-http-read-out-of-a-database-transaction) · [Three-case shop](#try-the-three-case-shop)

## 1. Build the CLI

Want the packaged CLI instead? [Download SIV 0.1.1](https://github.com/matrujillo10/siv/releases/tag/v0.1.1) for Apple Silicon or Debian 12 amd64. This walkthrough uses the source checkout and its local build.

Use **Bash or Zsh** with Unix commands. Keep one terminal open for the whole
walkthrough. PowerShell and Command Prompt use different syntax.

**First time here?** Get [Git](https://git-scm.com/install/),
[Rust and Cargo via rustup](https://rust-lang.org/tools/install/) and
[Python 3](https://www.python.org/downloads/) (3.10 or newer). Reopen your
terminal after installation. You'll also need a C compiler and linker.

Once you have access to the repository, run these commands from the folder
where you want to keep SIV. Skip this block if you already have the source.

```bash
git clone --depth 1 https://github.com/matrujillo10/siv.git
cd siv
```

Run the rest from the **repository root**, the folder containing
[Cargo.toml](../Cargo.toml). The first build needs network access unless
the [pinned Rust toolchain](../rust-toolchain.toml) and dependencies are cached.
The extractor uses Python's standard library. You don't need Django, boto3, a database
or access to S3. Install [Z3](https://github.com/Z3Prover/z3/releases) on your `PATH` before running SIV. Verify that `z3 --version` works.

```bash
python3 --version
cargo build --locked -p siv-cli --target-dir target
./target/debug/siv --version
```

The version starts with `siv 0.1.1` and includes the revision when available. You'll use that local executable below.

## 2. Find the bug

Make a practice copy. Keep the whole package together so the [relative paths](../examples/no-io-in-tx/quickstart/siv/deps.toml)
to the rule and extractor keep working. The commands print the path to the file you'll edit.

```bash
demo=$(mktemp -d)
cp -R examples/no-io-in-tx "$demo/"
project="$demo/no-io-in-tx/quickstart"
printf '%s\n' "$project/app/checkout.py"
./target/debug/siv --project "$project" run
```

**Expect exit 1.** The extractor marks both `boto3.client` and `put_object`
as external I/O. This counts recognized calls, not network requests. The CLI reports
two findings at the same line. Each `tuple` pairs the transaction with one
external call. Here is an excerpt from the report.

```text
Guarantee Report (checkout) — total=1 pass=0 fail=1 error=0 no_evidence=0 skipped=0 unclassified=0
  L1 consistency: PASS, scope=6, rules=1
  Extractors (1):
    - python-transactions 0.3.0 — 5 entities, 4 relations, 8 declared blind spot(s)
      target app (required): 2 matched files
  [FAIL] reliability.no_io_in_tx (L2: declarative_exact, 2 tuples)
    extractors: python-transactions (8 declared blind spot(s), see Blind spots)
    - app/checkout.py:6: Code running inside a database transaction must not reach external I/O without crossing a post-commit or async boundary (violating entity: app.checkout.place#tx@6; tuple: app.checkout.place#tx@6, io:app:boto3.client) (docs relative to ruleset no-io-in-tx: ./docs/no_io_in_tx.md)
    - app/checkout.py:6: Code running inside a database transaction must not reach external I/O without crossing a post-commit or async boundary (violating entity: app.checkout.place#tx@6; tuple: app.checkout.place#tx@6, io:app:boto3.client.put_object) (docs relative to ruleset no-io-in-tx: ./docs/no_io_in_tx.md)
  Blind spots (what a passing verdict does not cover):
    extractor python-transactions (affects: reliability.no_io_in_tx)
      - Each target is analysed on its own ...
```

The full report ends with a `Blind spots` section that lists every limitation the extractor
declares (here eight). It says what a passing verdict does not cover: for example, calls
on objects of unknown type are not resolved, so I/O behind them is not seen.
`L1 consistency: PASS` means the rule is consistent within scope 6.
The report still fails because the application violates that rule.

The report uses two different starting directories. The location `app/checkout.py:6`
is relative to your practice project and marks the **start of the transaction**.
The `docs` path is relative to the `no-io-in-tx` package listed under `[rulesets]`
in `siv/deps.toml`. Here `./docs/no_io_in_tx.md`
points to [the rule guide](../examples/no-io-in-tx/docs/no_io_in_tx.md)
inside `examples/no-io-in-tx/`.

Read the two Python files to see what happens inside the transaction.

```bash
cat "$project/app/checkout.py"
cat "$project/app/storage.py"
```

In [checkout.py](../examples/no-io-in-tx/quickstart/app/checkout.py), the decorator
on line 6 keeps the transaction open throughout `place`. Line 9 calls `upload`.
In [storage.py](../examples/no-io-in-tx/quickstart/app/storage.py), lines 5 and 6
create the S3 client and write the audit object.

| From | Calls | Location |
| --- | --- | --- |
| Transaction | `place` | checkout.py:6 |
| `place` | `upload` | checkout.py:9 |
| `upload` | `boto3.client` | storage.py:5 |
| `upload` | `client.put_object` | storage.py:6 |

Check what the extractor found before you change anything.

```bash
./target/debug/siv --project "$project" facts --stats
```

Look for `entities=5 relations=4`. The five nodes are the transaction, two functions
and two external operations. The four relationships are the calls in the table.

## 3. Defer the upload

Replace the last line of `place` in the practice copy. The lambda gives Django
a function to run after a successful commit. Passing the result of `upload(...)`
to `on_commit` would execute the upload immediately.

```diff
-    upload(f"audit/{order.id}", b"")
+    transaction.on_commit(lambda: upload(f"audit/{order.id}", b""))
```

Run this block to apply that exact edit and repeat the check. If you made the
edit in your editor, run only the last command.

```bash
sed -i.bak 's|^    upload(f"audit/{order[.]id}", b"")$|    transaction.on_commit(lambda: upload(f"audit/{order.id}", b""))|' "$project/app/checkout.py"
./target/debug/siv --project "$project" run
```

```text
Guarantee Report (checkout) — total=1 pass=1 fail=0 error=0 no_evidence=0 skipped=0 unclassified=0
  L1 consistency: PASS, scope=6, rules=1 (cached)
  Extractors (1):
    - python-transactions 0.3.0 — 6 entities, 5 relations, 8 declared blind spot(s)
      target app (required): 2 matched files
  [PASS] reliability.no_io_in_tx (L2: declarative_exact, 2 tuples)
    extractors: python-transactions (8 declared blind spot(s), see Blind spots)
```

**Exit 0 means the extracted graph passed.** Both runs checked two pairs,
one transaction against each recognized S3 call. The new path crosses a post-commit
hook. The [rule](../examples/no-io-in-tx/rules/no_io_in_tx.siv) allows that path.
This check says nothing about retries or recovery if the upload fails after commit.

## 4. Check the evidence

Repeat extraction from scratch and save the new facts so you can inspect the updated counts. Use `--no-cache` for a one-off verification that leaves the stored counts unchanged.

```bash
./target/debug/siv --project "$project" run --invalidate-cache
./target/debug/siv --project "$project" facts --stats
```

The check should still pass. The first line of the statistics now includes
`entities=6 relations=5`. The hook adds a node and replaces one direct call
with two links. The report's `2 tuples` counts the pairs evaluated by the
rule, while `facts --stats` counts the whole extracted graph.

**Keep related files in one target.** The [runtime configuration](../examples/no-io-in-tx/quickstart/siv/runtime.toml)
uses `targets = ["app"]`. With the original bug still present, splitting
`app/checkout.py` and `app/storage.py` into separate targets produced a
**PASS with the same two pairs**. The extractor lost the call between them.
A nonzero count cannot guarantee that every edge was found.

**Check environment inputs.** If your own extractor needs a variable such as `JOB_MODE`, declare `pass_env = ["JOB_MODE"]` under its extractor table in `siv/runtime.toml`. SIV filters inherited environment variables. Changing a forwarded input can trigger extraction even without a file edit. The [extractor contract](reference/extractor-contract.md#environment-inputs) shows how to inspect names and presence with `--profile`.

Before relying on a check, try a known violation in your own test project.
Review [the extractor's blind spots](../examples/no-io-in-tx/extractors/python-transactions/README.md#known-blind-spots),
including implicit transactions, unresolved calls and unrecognized I/O wrappers.

### Experiment with an empty check

In a fresh copy, remove the only transaction decorator. The upload code is
still present, but there are now zero transactions to check. Inspect the verdict and count.

```bash
empty=$(mktemp -d)
cp -R examples/no-io-in-tx "$empty/"
empty="$empty/no-io-in-tx/quickstart"
sed -i.bak '/^@transaction.atomic$/d' "$empty/app/checkout.py"
./target/debug/siv --project "$empty" run
```

The run exits 0 and reports the empty domain.

```text
  [PASS (0 tuples evaluated)] reliability.no_io_in_tx (L2: declarative_exact, 0 tuples)
```

This is a *vacuous pass*. With no applicable transaction, the rule cannot find
a violation. In a real project, check the source paths, transaction conventions
and [extractor options](../examples/no-io-in-tx/extractors/python-transactions/README.md#options-extractorspython-transactionsoptions-in-sivruntimetoml)
before accepting that result.

## 5. Check the rule with Z3

First, run the package examples from the repository root. The focused test checks
both permitted and forbidden transaction scenarios without invoking Z3 or
changing a certificate. A passing test means the rule returned the expected
answer on each example, including the one that should fail.

```bash
./target/debug/siv test examples/no-io-in-tx --rule reliability.no_io_in_tx
```

With [Z3](https://github.com/Z3Prover/z3/releases) on your `PATH`, try both commands against the
**original, uncorrected** example.

```bash
./target/debug/siv --project examples/no-io-in-tx/quickstart check --strict
./target/debug/siv --project examples/no-io-in-tx/quickstart run
```

The first command exits 0.

```text
[L1 (Composed) PASS] scope=6 rules=1 bound_classes=2 exceptions_checked=0 opaque=0
```

The second still reports `FAIL` at `app/checkout.py:6` and exits 1.

- `check --strict` checks the composed rule model with Z3. It treats warnings as
  failures. The result applies within the reported scope, here 6.
- `run` checks consistency and evaluates the application's extracted facts. Review the count to see how many pairs were evaluated.

A consistent rule can catch a bug. If `check` cannot launch `z3`, it exits 3.
You can still run the Python check.

## When a callback argument runs before commit

A developer sees `on_commit` in a review. They expect the carrier to buy
a shipping label only after the order commits. Read the
[checkout function](../examples/no-io-in-tx/shipping/app/checkout.py)
in the order Python evaluates it.

```python
@transaction.atomic
def ship(parcel):
    parcel.save()
    transaction.on_commit(
        partial(
            email_label,
            buy_label(parcel.pk),
        )
    )
```

1. The transaction starts at `app/checkout.py:8`. The parcel gets its ID.
2. Python calls `buy_label(parcel.pk)` to produce an argument for `partial`.
   In [carrier.py](../examples/no-io-in-tx/shipping/app/carrier.py), line 6
   sends the request and line 7 reads the response.
3. Django receives a callback that can email the label. A rollback
   discards that callback. The purchase request has already gone out.

Run these separately from the SIV checkout. Review the
[extractor](../examples/no-io-in-tx/extractors/python-transactions/src/extract.py)
and [driver](../examples/no-io-in-tx/shipping/check.py) first.
The first check intentionally exits 1. The driver expects that failure,
then tests the fix in a temporary copy. Neither command runs the app.

```bash
export PATH="$PWD/target/debug:$PATH"
./target/debug/siv --project examples/no-io-in-tx/shipping run
python3 examples/no-io-in-tx/shipping/check.py
```

**Two findings, one purchase.** The [same invariant](../examples/no-io-in-tx/rules/no_io_in_tx.siv)
evaluates two transaction/I/O pairs. Each failing tuple starts with
`app.checkout.ship#tx@8`. Its second member identifies `urlopen` or
`urlopen.read`. The call to `email_label` goes through the boundary.

The [repair](../examples/no-io-in-tx/shipping/fixed/checkout.py) passes a
value already in memory. The callback now owns both remote calls.

```python
def dispatch(parcel_id):
    email_label(buy_label(parcel_id))


@transaction.atomic
def ship(parcel):
    parcel.save()
    transaction.on_commit(
        partial(dispatch, parcel.pk)
    )
```

### Prove that the calls are still visible

A pass could also mean the extractor lost the callback edge. The driver
keeps the repaired Python files unchanged and removes just
`, avoiding: AsyncBoundary` from the rule in its temporary copy.

| Policy on the fixed code | Findings at `app/checkout.py:12` |
|---|---:|
| Respect the post-commit boundary | 0 |
| Follow all calls through `dispatch` | 2 |
| Restore the boundary | 0 |

The middle check finds both HTTP operations again. The driver expects
that failure. It then restores the original code and verifies both findings
return at line 8. Only the complete sequence exits 0.

The [optional Django experiment](../examples/no-io-in-tx/shipping/README.md)
uses an in-memory database and a fake HTTP transport to test the timing
independently. Both rollbacks leave zero rows. Only the original sends a
purchase request. The check says nothing about retries if the callback
fails after the commit.

## Move an external HTTP read out of a database transaction

The upload can wait until commit. What if the write needs the response?
In [inventory.py](../examples/no-io-in-tx/inventory-sync/app/inventory.py),
`sync_stock` updates an item from a warehouse snapshot. Deferring the read
with `on_commit` would leave the update without a quantity or revision.

Use the [local CLI](#1-build-the-cli) and a fresh copy from the repository root.
This exercise runs the Python extractor and the rule. SIV reads both files
without importing Django or Requests, contacting a warehouse or running the app.
The CLI stores extracted facts locally in SQLite.

```bash
stock_demo=$(mktemp -d)
cp -R examples/no-io-in-tx "$stock_demo/"
stock="$stock_demo/no-io-in-tx/inventory-sync"
./target/debug/siv --project "$stock" run
```

Expect **FAIL (exit 1)** at `app/inventory.py:16`, where the transaction begins.
Line 17 calls `select_for_update().get(...)`. On a backend that supports
`SELECT FOR UPDATE`, the row can remain locked while line 18 waits for
[warehouse.py:5](../examples/no-io-in-tx/inventory-sync/app/warehouse.py).

```bash
./target/debug/siv --project "$stock" facts --stats
```

Look for `entities=5 relations=5`. The transaction reaches the HTTP call
through a helper in a second file. Both files share [one target](../examples/no-io-in-tx/inventory-sync/siv/runtime.toml).

```text
sync_stock#tx@16
├── fetch_stock → requests.get
└── apply_snapshot
```

### Fetch first, then update

Move just the read. Keep the row lookup and the revision guard inside the block.

```diff
+    snapshot = fetch_stock(sku)
     with transaction.atomic():
         item = items.select_for_update().get(sku=sku)
-        snapshot = fetch_stock(sku)
         return apply_snapshot(item, snapshot)
```

Apply the edit to the practice copy with this command.

```bash
python3 - "$stock/app/inventory.py" <<'PYTHON'
from pathlib import Path
import sys

path = Path(sys.argv[1])
lines = path.read_text().splitlines(keepends=True)
assert lines[15].strip() == "with transaction.atomic():"
assert lines[17].strip() == "snapshot = fetch_stock(sku)"
lines.insert(15, lines.pop(17)[4:])
path.write_text("".join(lines))
PYTHON
```

Repeat the check with a fresh extraction.

```bash
./target/debug/siv --project "$stock" run --invalidate-cache
./target/debug/siv --project "$stock" facts --stats
```

Expect **PASS (exit 0)** and `entities=5 relations=4`. The transaction now starts
on line 17 and still calls `apply_snapshot`. The enclosing function still calls
`fetch_stock`, but the transaction no longer does. Each check evaluates one pair
consisting of a transaction and an HTTP operation. The [CLI test](../crates/siv-cli/tests/cli_tests.rs)
checks the verdicts and the remaining calls.

[Compare both paths in a static diagram](assets/inventory-sync.png). The row
lock shown in the diagram requires a backend that supports `SELECT FOR UPDATE`.
On SQLite, Django ignores `select_for_update()`.

### What the pass leaves open

- **Extraction.** Separate targets can hide the cross-file call. The extractor can
  recognize a module-level `requests.Session()` constructor yet miss `http.get()`
  on that object inside a function. Check a known violating example.
  Counts alone cannot guarantee that every edge was found.
- **Transaction scope.** An outer transaction can still enclose the read. An
  implicit transaction such as Django's `ATOMIC_REQUESTS` can escape detection.
- **Data.** The snapshot can age before the lock is acquired. The guard skips
  revisions less than or equal to the stored one. This assumes an existing row,
  comparable monotonic revisions per SKU and writers that follow the same protocol.
  It cannot reconcile revision resets, equal revisions with different quantities,
  local edits or reservations. SIV does not verify row locking, freshness or
  consistency.

## Try the three-case shop

The [larger project](../examples/no-io-in-tx/example-project/) uses the same
rule on an SMTP alert to the export team, an HTTP call and an invoice export. This is a different S3 call from the one in the
[checkout fixture](../examples/no-io-in-tx/extractors/python-transactions/l2/fixtures/large/).
With the [CLI built](#1-build-the-cli), make a fresh practice copy from the repository root.

```bash
shop_demo=$(mktemp -d)
cp -R examples/no-io-in-tx "$shop_demo/"
shop="$shop_demo/no-io-in-tx/example-project"
printf '%s\n' "$shop"
./target/debug/siv --project "$shop" run
```

Expect exit 1 with **seven findings for one rule**: one per pair of transaction and external call, in three transactions. Try these edits in order,
repeating the check after each. All paths are relative to `$shop`.

| Location | Edit | Findings left |
| --- | --- | --- |
| [billing.py](../examples/no-io-in-tx/example-project/app/billing.py), line 13 | Replace `self.announce(invoice)` with `transaction.on_commit(lambda: self.announce(invoice))`. | 4 |
| [orders.py](../examples/no-io-in-tx/example-project/app/orders.py), line 10 | Move `requests.post(...)` four spaces left, outside `with session.begin()`. | 3 |
| [exports.py](../examples/no-io-in-tx/example-project/app/exports.py), lines 12–14 | Move the block from `s3 =` through `subprocess.run(...)` four spaces left, outside `with transaction.atomic()`. | 0 |

The final run exits 0 with 35 pairs evaluated. These edits isolate the transaction
boundary. A production export also needs a plan for failures after commit.

## Explore the Golden Set

The [Golden Set](../examples/golden-set/) combines tenant, retention and timeout
policies. With Z3, inspect the resolved bindings and check the composed rules.

```bash
./target/debug/siv --project examples/golden-set/project binder --resolved
./target/debug/siv --project examples/golden-set/project check --strict --scope 4
./target/debug/siv --project examples/golden-set/project emit-rules --check
```

The Golden Set uses the Rust [`siv-extract-sql`](../stdlib/sql/README.md) extractor
and the zero-dependency Python [`topology-json-extractor`](../examples/golden-set/extractors/topology-json-extractor/README.md).
No `pip install` is required; build `siv-extract-sql` and put `target/debug` on `PATH`
when running `siv run` on the Golden Set:

```bash
cargo build --locked -p siv-cli -p siv-extract-sql --target-dir target
PATH="$PWD/target/debug:$PATH" siv --project examples/golden-set/project run --static
```

The [CI workflow](../.github/workflows/ci.yml) shows the full setup order.

## Where to go next

- [Follow 210 rules in a production monorepo](../examples/field/production/README.md) and try the working tree, Git hook and CI example.
- [Bring the rule to your own Python project](../examples/no-io-in-tx/README.md#applying-it-to-your-project).
- [Run the rule scenarios and extractor fixtures](../examples/no-io-in-tx/README.md#tests).
- [Read the language guide](spec/siv-language.md) or [write an extractor](../sdk/python/README.md).
