# No external I/O inside database transactions

The [rule](rules/no_io_in_tx.siv) forbids paths from a transaction to external
I/O unless the path crosses a recognized post-commit boundary. Read
[why it matters](docs/no_io_in_tx.md) or [follow the first tutorial](../../docs/tutorial.md).

| Project | What to look for |
| --- | --- |
| [Quickstart](quickstart/app/) | Checkout calls the S3 audit helper in a second file. Defer the upload with Django’s `on_commit`. |
| [Shipping](shipping/README.md) | The callback defers only the email. Verify the purchase path statically and observe it across an actual rollback. |
| [Inventory sync](inventory-sync/app/) | On backends supporting `SELECT FOR UPDATE`, a row can stay locked during an HTTP read. [Fetch first](../../docs/tutorial.md#move-an-external-http-read-out-of-a-database-transaction), then check the revision inside the transaction. |
| [Three-case shop](example-project/) | Seven findings across three transactions involving SMTP, HTTP, storage and a subprocess. The deferred alert and the clean module have no findings. |

From the repository root with the [CLI built](../../docs/tutorial.md#1-build-the-cli)
and Python 3.10+ on `PATH`, run any command. Each original project exits 1.

```bash
./target/debug/siv --project examples/no-io-in-tx/quickstart run
./target/debug/siv --project examples/no-io-in-tx/shipping run
./target/debug/siv --project examples/no-io-in-tx/inventory-sync run
./target/debug/siv --project examples/no-io-in-tx/example-project run
```

## Applying it to your project

1. Declare the rule package and its extractor in [`siv/deps.toml`](quickstart/siv/deps.toml).
   Adapt the paths to your layout. Local dependency paths start at the directory
   containing `deps.toml`. Git dependencies are also supported.
2. Review the [extractor code](extractors/python-transactions/src/extract.py) before
   enabling `trusted = true` for an external dependency. In [`siv/runtime.toml`](quickstart/siv/runtime.toml),
   point `targets` at a common source directory. The extractor analyzes each
   target independently, so it cannot follow calls across targets.
3. Use [`siv/binder.siv`](quickstart/siv/binder.siv) to map Python callables and
   hooks to the [Execution model](metamodel.siv). Activate the rule in
   [`siv/ruleset.siv`](quickstart/siv/ruleset.siv).
4. Configure custom transaction wrappers, I/O calls, hooks and source roots with
   [extractor options](extractors/python-transactions/README.md#options-extractorspython-transactionsoptions-in-sivruntimetoml).
5. Inspect the tuple count and `siv facts --stats`. A run can
   pass vacuously when it detects no transactions. Counts alone cannot establish
   that a call was resolved. Check a known violation and review the
   [blind spots](extractors/python-transactions/siv.extractor.toml).

## Tests

From the repository root, compare the extracted facts with the three fixtures
and run the Python unit tests.

```bash
./target/debug/siv certify examples/no-io-in-tx/extractors/python-transactions
python3 -m unittest discover -s examples/no-io-in-tx/extractors/python-transactions/tests
```

With Z3 available, check the rule against positive and negative scenarios and
run the [CLI integration tests](../../crates/siv-cli/tests/cli_tests.rs).

```bash
./target/debug/siv certify examples/no-io-in-tx
cargo test --locked -p siv-cli --test cli_tests cli_no_io_in_tx
```
