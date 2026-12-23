# `data.primary_key`

## Why this invariant exists
A table without a primary key has no row identity: updates and deletes cannot target one row safely, logical replication and most change-data-capture tools need a key (Postgres refuses `UPDATE`/`DELETE` on a published table without a replica identity), and ORMs and migrations tools make assumptions about it.

## What the rule checks
Every table classified as `Data.Table` (every table `siv-extract-sql` extracts, tenant-scoped or not) has a primary key (`has_primary_key`). A `UNIQUE NOT NULL` index is not a primary key for this rule. The final replayed state counts: `ALTER TABLE ... ADD PRIMARY KEY` in a later migration fixes an earlier table; `DROP CONSTRAINT` of the key breaks it again.

## Intended exceptions
Some tables legitimately have no key: an import staging table, an append-only log. Waive them with a documented exception on the binding that classifies the table, never by silently excluding the table from the binder:

```
exceptions acme {
  except data.primary_key
    for siv_stdlib_data.tables
    when name == "legacy_import"
    because "Staging table truncated by the nightly import"
}
```

## What it cannot see
Whether the key is a good one. Temporary tables are not extracted (declared blind spot) and tables created by dynamic DDL in `DO` blocks or function bodies are not seen.
