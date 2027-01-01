# Database access in a modular Python app

Each feature has an HTTP controller, a service and a db package. The example uses PostgreSQL-style queries. SIV parses the source with Python's standard library without importing the application or connecting to Postgres.

From the SIV repository root, use an installed SIV 0.1.1 and Python 3.10 or later. Review the local extractor before running it. This example is in the source tree and is separate from the prebuilt 0.1.1 downloads.

```bash
siv --project examples/python-layers run
```

The initial result is exit 1. The service in app/users/service.py calls conn.execute directly on line 5. The import rule passes. The queries rule reports that line. In a working copy, replace app/users/service.py with fixed/service.py. The service now imports find_user from its own db package. Repeating the check returns exit 0.

Run both versions and additional boundary cases in a temporary copy without editing the example.

```bash
python3 examples/python-layers/test_example.py
```

## Check the binding from source

With a current source build, run `siv --project examples/python-layers test --integration`.
The [compliant case](siv/integration/database-query.toml) keeps the query in the database layer.
The [violating case](siv/integration/inline-query.toml) also issues one in a service. It checks
the identity of the offending call. Changing the binding to select only database-layer calls
makes this test fail even though the rule and extractor each work independently.

## Scope

The extractor reports method calls named execute, executemany, executescript, query, fetch, fetchrow and fetchval. It reports absolute imports from app, requests, httpx and aiohttp. Relative imports stop extraction in this sample. An unrelated method can match. Unlisted APIs, indirect calls, re-exports and dynamically loaded modules may be missed. Identifiers use source order within each file and may change after edits.

Controllers import their own service. A service can use its own db, another service or a client. A db package may import another module's db.tables for joins. This checks the module name only. Keep that module limited to table definitions. Clients and common utilities cannot import either feature. A passing report does not certify runtime behavior, join usage, database permissions or application correctness.
