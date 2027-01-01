# `siv-extract-sql`

The `Data` surface of `siv-stdlib`: a Rust companion binary that replays SQL DDL / migration files with [`sqlparser`](https://crates.io/crates/sqlparser) (0.64) into the final schema and emits it as `Fact IR`: tables, columns, indexes, foreign keys and Postgres row-level-security policies. It is the production successor of the Python reference extractor in `examples/golden-set/extractors/sql-schema-extractor`, not a port of its heuristics: for example `indexed` comes from real indexes and constraints, never from column names.

This directory is both the Cargo crate (package and binary `siv-extract-sql`, built on `siv-extractor-sdk`) and the siv extractor package (`siv.extractor.toml`, `schema.siv`, `l2/fixtures/`).

The starter rules over these facts live in [`stdlib/rulesets/data`](../rulesets/data/README.md) (binder preset: [`stdlib/presets/data`](../presets/data/README.md); runnable example project: [`stdlib/examples/data`](../examples/data/README.md)).

## Install and use

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-sql
export PATH="$PWD/target/debug:$PATH"
```

SIV resolves `command = ["siv-extract-sql"]` beside the physical `siv`
binary. Keep both executables together. The companion must be a regular
file. A symlink or another copy elsewhere on PATH will not work.

Add `sql = { path = "<path to stdlib/sql>" }` under `[extractors]` in
`siv/deps.toml`. Review the external package before authorizing it in
`siv/runtime.toml` as shown here.

```toml
[extractors.sql]
targets = ["db/migrations"]      # one migration directory = one scope
trusted = true

[extractors.sql.options]         # all optional
dialect = "postgres"             # postgres (default) | mysql | sqlite | generic
default_schema = "public"        # where unqualified names live; default per dialect (below)
file_order = "listed"            # listed (default) | natural
```

An unknown dialect, an unknown option key or a wrongly typed option is a payload error (exit 1, nothing on stdout).

## Replay semantics

- `cache_scope = "per_target"`: each target (a migration directory) is replayed on its own, in order, to the **final** schema; nothing is emitted for intermediate states. A table (`sql:<schema>.<table>`) defined by two targets is an error.
- **File order.** The host lists a scope's files already sorted byte-wise on the project-relative path, and the extractor replays them in exactly that order: zero-padded prefixes (`001_`, `002_`, timestamps of equal width) work. With `file_order = "natural"` digit runs compare as numbers instead, so Flyway-style `V1__`, `V2__`, `V10__` replay in version order. Within a file statements run top to bottom.
- Facts carry the `file:line` of the statement that last defined the entity (below). Lines are the real first-token line of each statement, taken from the sqlparser token spans (column lines from the column's identifier span); nothing is estimated.
- Session state: `search_path` starts at `default_schema` at the beginning of **every file** (each migration file is treated as its own session).

### Modelled statements

| Statement | Effect |
|---|---|
| `CREATE TABLE [IF NOT EXISTS] [schema.]t (...)` | columns (type, NOT NULL, DEFAULT, serial, identity/generated, AUTO_INCREMENT), inline and table-level `PRIMARY KEY`, `UNIQUE`, `FOREIGN KEY`/`REFERENCES`, `CHECK`, `EXCLUDE`, MySQL `KEY`/`INDEX`/`FULLTEXT`/`SPATIAL`. Foreign keys resolve after the whole statement, so declaration order inside it does not matter. `TEMPORARY` tables are ignored (and may be altered/dropped by name). |
| `ALTER TABLE [IF EXISTS] [ONLY] t ...` | `ADD [COLUMN] [IF NOT EXISTS]`, `DROP COLUMN [IF EXISTS] [CASCADE]`, `RENAME COLUMN`, `RENAME TO`, `ADD CONSTRAINT` (PK, UNIQUE, FK, CHECK, EXCLUDE, `PRIMARY KEY\|UNIQUE USING INDEX`), `DROP CONSTRAINT [IF EXISTS] [CASCADE]` (dropping a PRIMARY KEY/UNIQUE that a foreign key references is an error unless `CASCADE`, which drops those foreign keys, as in Postgres), `RENAME CONSTRAINT`, `ALTER COLUMN` `SET/DROP NOT NULL`, `SET/DROP DEFAULT`, `[SET DATA] TYPE`, `ADD GENERATED`; `ENABLE/DISABLE/FORCE/NO FORCE ROW LEVEL SECURITY`; MySQL `CHANGE`/`MODIFY COLUMN`, `DROP PRIMARY KEY`/`FOREIGN KEY`/`INDEX`. Triggers, rules, `OWNER TO`, `REPLICA IDENTITY`, `SET [UN]LOGGED` and MySQL `ALGORITHM`/`LOCK` are skipped as schema-neutral. |
| `DROP TABLE [IF EXISTS] a, b [CASCADE]` | removes tables; as in Postgres, a table or column that another table's foreign key depends on is an error unless `CASCADE`, which removes those foreign keys. Dropping a column also drops the indexes containing it and its own foreign keys. |
| `CREATE [UNIQUE] INDEX [CONCURRENTLY] [IF NOT EXISTS] [name] ON t [USING m] (a, lower(b) ...) [WHERE ...]` | multi-column, expression and partial indexes. `DROP INDEX [IF EXISTS]` (MySQL `DROP INDEX i ON t`), `ALTER INDEX ... RENAME TO`. An index that backs a constraint cannot be dropped by `DROP INDEX` (error, as in Postgres). |
| `CREATE/ALTER/DROP POLICY` | `AS PERMISSIVE\|RESTRICTIVE`, `FOR cmd`, `TO roles`, `USING`, `WITH CHECK`; `ALTER POLICY` changes only the clauses it names, or renames. |
| `DROP SCHEMA [CASCADE]`, `ALTER SCHEMA ... RENAME TO`, `RENAME TABLE a TO b` (MySQL) | drop/rename of a schema (non-empty schema without `CASCADE` is an error). |
| `SET [SESSION\|LOCAL] search_path`, `RESET search_path`, `SELECT set_config('search_path', ...)` (Postgres), `USE db` (MySQL) | selects where unqualified names are created and resolved (first schema creates; lookup walks the path). `SET LOCAL` ends at `COMMIT`. A `"$user"` entry is ignored. |

### Skipped (cannot change tables, columns, indexes, foreign keys or policies)

DML (`INSERT/UPDATE/DELETE/MERGE/COPY/TRUNCATE`), `SELECT`, `GRANT/REVOKE/ALTER DEFAULT PRIVILEGES`, `COMMENT`, `BEGIN/COMMIT/SAVEPOINT`, `SET` of anything but `search_path`, `CREATE`/`DROP`/`ALTER` of extensions, functions, procedures, triggers, rules, sequences, types, domains, collations, roles, schemas (`CREATE SCHEMA`), views and materialized views, `VACUUM/ANALYZE/EXPLAIN/LOCK/LISTEN/NOTIFY`, MySQL `SHOW`, SQLite `PRAGMA`. Function and procedure bodies are single opaque tokens; a Postgres `DO` block is skipped without being parsed. This is a **declared blind spot**: DDL executed inside them is not replayed.

### Fails closed (exit 1, `error: <file>:<line>: <message>` on stderr, nothing on stdout)

- **Parse error.** The statement is not valid for the dialect, or sqlparser does not support it (for example `COPY ... FROM stdin` data blocks of `pg_dump`, `ALTER COLUMN SET STATISTICS`). The error names the file and the line of the failure.
- **A schema change that is not modelled:** `CREATE TABLE ... LIKE | AS SELECT | INHERITS | PARTITION OF | CLONE | EXTERNAL`, `SELECT ... INTO` a permanent table, `CREATE FOREIGN TABLE`, `CREATE VIRTUAL TABLE`, `ALTER TABLE ATTACH/DETACH PARTITION` and any other `ALTER TABLE`/`ALTER COLUMN`/`ALTER SCHEMA` operation not listed above, `ROLLBACK` (it would discard schema changes), catalog-qualified names (`db.schema.table`), and every statement kind the extractor has not classified as schema-neutral.
- **A reference to something that does not exist at that point in the replay:** table, column, index, constraint, policy, or a foreign key's referenced table/columns (Postgres also requires the referenced columns to carry a matching non-partial unique index or primary key); and contradictions such as creating an existing table, adding an existing column, a second primary key, a duplicate index/constraint/policy name. `IF [NOT] EXISTS` forms are honoured.

## Output

Entity types come from the metamodel `sql` in [`schema.siv`](schema.siv) (`l2/` certifies every emitted attribute and relation against it). Attribute lists are comma-joined strings (the schema language has no list type); the relations carry the same information as entity references.

| Type | Attributes |
|---|---|
| `sql.Table` | `schema`, `name`, `rls_enabled`, `rls_forced`, `has_primary_key` |
| `sql.Column` | `name`, `data_type`, `nullable`, `has_default`, `primary_key` (member of the PK), `unique` (a non-partial unique index/constraint on exactly this column), `indexed` |
| `sql.Index` | `name`, `unique`, `origin` (`index`, `primary_key`, `unique`, `exclude`), `method` (`btree` unless `USING` says otherwise), `partial`, `has_expressions`, `columns` (plain columns in order; expression elements are omitted) |
| `sql.ForeignKey` | `name`, `columns`, `ref_schema`, `ref_table`, `ref_columns`, `on_delete`, `on_update` (`NO ACTION` when absent), `indexed` |
| `sql.Policy` | `name`, `command` (`ALL`, `SELECT`, ...), `roles` (comma-joined, sorted; `public` when absent), `permissive`, optional `using_expr`, `check_expr` (normalized SQL text from sqlparser, not evaluated) |

Relations (one unary edge per target), emitted under their **full canonical name** `sql.<Receiver>.<relation>` exactly as `schema.siv` declares them: `sql.Table.columns`, `sql.Table.indexes`, `sql.Table.foreign_keys`, `sql.Table.policies`, `sql.Index.columns`, `sql.ForeignKey.columns`, `sql.ForeignKey.referenced_columns`, `sql.ForeignKey.references` (to the referenced `Table`). A binder refers to them by that name (`bind relation sql.Table.columns as Data.Table.has_column`); the short form `Table.columns` is not emitted and does not bind.

Index records cover `PRIMARY KEY`, `UNIQUE` and `EXCLUDE` constraints too (`origin` tells them apart), so "which columns are covered" has one answer. `CHECK` constraints produce no entity.

**`indexed`** is true when the column is the **leading** column of a **non-partial** index of any origin (`CREATE INDEX`, primary key, unique, exclude, MySQL `KEY`). A column that is second in a composite index, led by an expression, or covered only by a partial index is not `indexed`; a table's `id`/`tenant_id` is not `indexed` unless something indexes it.

**`ForeignKey.indexed`** is true when some **non-partial** index of the referencing table (any origin) starts with exactly the key's columns, in any order and possibly followed by more columns: for `FOREIGN KEY (a, b)`, an index on `(b, a)` or `(a, b, c)` qualifies; `(a)`, `(c, a, b)`, an index led by an expression or a partial index does not. It is what `Column.indexed` cannot say for a composite key.

**`nullable`**: not `NOT NULL`, not in a primary key, not `serial`. Dropping a primary key keeps its columns `NOT NULL` (as Postgres does). SQLite quirk: in an ordinary rowid table a primary-key column is only non-null for a single `INTEGER` column; every primary-key column of a `STRICT` or `WITHOUT ROWID` table is non-null. **`has_default`** is true for `DEFAULT`, `serial`, identity/generated columns and `AUTO_INCREMENT`: the column can be omitted from an `INSERT`. **`data_type`** is sqlparser's rendering, lower-cased unless it holds a quoted identifier or string literal; no alias normalization (`int`, `integer`, `int4` stay distinct).

### IDs (stable, never derived from `file:line`)

| Entity | ID |
|---|---|
| Table | `sql:<schema>.<table>` |
| Column | `sql:<schema>.<table>.<column>` |
| Index | `sql:<schema>.<table>#idx:<name>` |
| Foreign key | `sql:<schema>.<table>#fk:<name>` |
| Policy | `sql:<schema>.<table>#policy:<name>` |

Each part is the identifier's *comparison key* (see case rules), escaped: letters, digits, `_`, `$`, `-` stay; everything else becomes `%XX` per UTF-8 byte (so `.`/`#` in a name cannot make an ID ambiguous). A renamed table or column gets a new ID, as it is a new identity for a baseline.

Names the SQL leaves out are synthesized with Postgres' convention, independent of file and line: `<t>_pkey`, `<t>_<cols>_key` (unique), `<t>_<cols>_idx` (index), `<t>_<cols>_fkey`, `<t>_<cols>_excl`; an expression element is spelled `expr`; a collision adds a number to the last column part. Postgres' 63-byte truncation is not applied, and for MySQL/SQLite these are names of the extractor's own, not catalog names. Renaming a column does not rename the constraints already created.

`source_file`/`line` are the statement that last defined the entity: its `CREATE`/`ADD`, a column's `ALTER COLUMN`/`RENAME`, an index's rename, a table's rename or RLS change, a policy's `ALTER`. Derived attributes (`indexed`, `unique`, `primary_key`) do not move a column's location. A multi-line statement reports the line of its first token; column and constraint definitions report their own line.

### Identifier case

| Dialect | Rule (ASCII only) | `default_schema` |
|---|---|---|
| `postgres` | unquoted folds to lower case, quoted is verbatim; compared exactly (`Users` = `users`, `"Users"` is another table) | `public` |
| `mysql` | schemas and tables exact (the Linux default), columns/indexes/constraints case-insensitive, spelling kept in `name` | `default` (`USE db` changes it) |
| `sqlite` | all case-insensitive, spelling kept in `name` | `main` |
| `generic` | all case-insensitive, spelling kept in `name` | `default` |

## Blind spots

The authoritative list is `blind_spots` in [`siv.extractor.toml`](siv.extractor.toml), shown in the Guarantee Report. In short: dynamic DDL in `DO`/function/trigger bodies; views, sequences, types, etc. are not extracted; unparsable or unmodelled statements fail the run instead of being skipped; schemas are not tracked as objects; synthesized names; `$user` in `search_path`; CHECK constraints and policy expressions are not interpreted; a `DROP CONSTRAINT` of an unknown name is accepted while the table has unnamed CHECK constraints.

## Performance

A 1000-statement history (100 tables; create, index, 6 alters, policy, insert and drop-column per table; 10 files; 2,696 records out) extracts in about 20 ms with the release binary (about 50 ms debug) on the development machine, dominated by process start. Cost is linear in statements apart from a scan of the tables for index-name and dependency lookups.

## Tests

```bash
cargo test -p siv-extract-sql                       # unit tests per statement kind + binary integration tests
cargo build -p siv-extract-sql && cp -r stdlib/sql /tmp/siv-sql-l2 \
  && PATH=target/debug:$PATH cargo run -p siv-cli -- certify /tmp/siv-sql-l2   # L2 certification (run on a copy)
```

The three fixtures are multi-file migration histories: `small` (one file), `medium` (create, evolve, RLS and a rename) and `large` (multi-schema, `set_config`/`SET search_path`, quoted identifiers, partial/expression/composite indexes, composite FKs, `DROP SCHEMA CASCADE`, opaque function/`DO` bodies, a temporary table, and `options.json` with `file_order = "natural"` for `V1`/`V2`/`V10` files). The host's incremental-determinism check only applies to `per_file` extractors, so it does not run for this `per_target` extractor; determinism is covered by the integration tests (identical bytes for identical input; IDs independent of formatting, file names and lines).
