# `reliability.no_io_in_tx`

## Why this invariant exists
A transaction that holds a connection or locks during external I/O can keep other work waiting. If checkout waits for a slow S3 upload, concurrent requests can exhaust the connection pool. Rolling back the database transaction cannot remove an object already written to S3.

## What the rule checks
For every transaction scope and every external I/O primitive in the call graph, the rule forbids a path

```
transaction scope  --calls-->  ...  --calls-->  external I/O
```

that does not cross a **post-commit boundary**. The scope reaches the I/O when the I/O is called directly inside the scope or, transitively, by any project function the scope calls. Paths through a node of kind `post_commit_hook` (for example `transaction.on_commit(callback)`) do not count: the callback runs after the commit.

The rule works on the `Execution` metamodel (`metamodel.siv`): `CallNode` with a `kind` of `function`, `tx_scope`, `external_io` or `post_commit_hook` (the latter is the `AsyncBoundary` subset) and the relation `calls`. It does not depend on a language or framework; the bundled `python-transactions` extractor produces these facts for Python, and any other extractor that maps its facts onto `Execution` works the same way.

## Compliant patterns
- Perform the external call **before** opening the transaction, or **after** it has committed, and keep only database work inside.
- Defer the side effect to a post-commit hook (`transaction.on_commit(...)` in Django, or the hook of your unit-of-work type, configured through the extractor's `post_commit_hooks` option) or to an outbox table that a worker drains.

## Reading a finding
A finding names the **transaction scope** (`<module>.<function>#tx@<line>`, reported at the line of the `with` / decorator). Open that function: the I/O is either called inside the scope or in a project function it calls.

## What it cannot see
The extractor is syntactic; read its `blind_spots` (`extractors/python-transactions/README.md`). In short: transactions that are implicit or managed by a framework, calls through objects whose class is not statically known (`self.repo.save()`), and I/O through wrapper libraries that are not listed in `options.io_calls` are not seen. A passing verdict means "no violation among the facts the extractor could see".
