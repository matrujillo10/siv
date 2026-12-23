# `data.foreign_key_indexed`

## Why this invariant exists
Postgres does not index the referencing side of a foreign key. Deleting or updating a row in the parent table scans the whole child table to look for referencing rows (holding locks while it does), and joins from parent to child have no index to use. The missing index is invisible until the child table is large.

## What the rule checks
Every foreign key (`Data.ForeignKey`, any table, any schema) has `indexed == true`: some **non-partial** index of the referencing table (a plain index, or a `PRIMARY KEY`, `UNIQUE` or `EXCLUDE` constraint) starts with exactly the key's columns, in any order. For a composite key `(a, b)` an index on `(b, a)` or `(a, b, c)` qualifies; `(a)` alone, `(c, a, b)` or an index on `(lower(a), b)` does not. A partial index (`WHERE ...`) does not qualify because the planner can only use it for queries that imply its predicate.

`ForeignKey.indexed` is computed by `siv-extract-sql`, so the rule is exact for every key, composite ones included.

## Fixing a finding
`CREATE INDEX CONCURRENTLY ON child (fk_column)`. If the parent is never deleted from nor updated and the child is small, waive the key with a documented exception rather than leaving the rule off.

## What it cannot see
Index method (a `hash` or `gin` index counts like a `btree`), and indexes that exist in the database but not in the migrations. Dynamic DDL in function or `DO` bodies is not replayed (declared blind spot of the extractor).
