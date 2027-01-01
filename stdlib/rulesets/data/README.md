# `siv-stdlib-data`: starter rules for SQL schemas

The `Data` surface of `siv-stdlib`: five rules over the `Data` metamodel ([`metamodel.siv`](metamodel.siv)) that real teams want on a relational schema, certified by `siv certify` and decided **exactly** from the facts of [`siv-extract-sql`](../../sql/README.md) (no heuristics: `indexed`, `rls_enabled`, `has_primary_key` come from the replayed DDL).

| Rule | Checks | Parameters |
|---|---|---|
| [`data.tenant_column`](docs/tenant_column.md) | every tenant-scoped table has a `NOT NULL` tenant column | `column_name: String = "tenant_id"` |
| [`data.rls_enabled`](docs/rls_enabled.md) | row-level security is enabled (optionally forced) on every tenant-scoped table | `require_force: Bool = false` |
| [`data.rls_has_policy`](docs/rls_has_policy.md) | every tenant-scoped table has at least one policy | none |
| [`data.primary_key`](docs/primary_key.md) | every table has a primary key | none |
| [`data.foreign_key_indexed`](docs/foreign_key_indexed.md) | every foreign key is backed by an index that starts with its columns | none |

Each docs page says why the invariant exists, what exactly is checked, how to fix a finding and what the rule cannot see.

## Use

A consumer project uses three packages and an extractor binary.
[Build the SQL companion](../../sql/README.md#install-and-use) beside `siv`.
See the [complete example](../../examples/data/README.md).

```toml
# siv/deps.toml
[rulesets]
siv-stdlib-data = { path = "<siv checkout>/stdlib/rulesets/data" }
[presets]
siv-stdlib-data-preset = { path = "<siv checkout>/stdlib/presets/data" }
[extractors]
sql = { path = "<siv checkout>/stdlib/sql" }
```

```
# siv/ruleset.siv
ruleset my_app {
  use data.tenant_column(column_name: "org_id")
  use data.rls_enabled(require_force: true)
  use data.rls_has_policy
  use data.primary_key
  use data.foreign_key_indexed
}
```

```
# siv/binder.siv
binder my_app {
  import preset "siv-stdlib-data-preset@0.1"
  override siv_stdlib_data.tenant_tables {
    exclude where name in ["organizations", "countries"]
    because "organizations is the tenant root, countries is shared reference data"
  }
}
```

## Which tables are tenant-scoped

`TenantScoped` is a **subset** of `Table` that the binder fills, because a rule parameter cannot express a set of tables (a binder `where` sees the raw attributes of one table). The preset binds every table outside `pg_catalog` / `information_schema` to `Data.Table` and to `Data.TenantScoped`: **tenant-scoped is the default, and leaving a table out is an explicit, reviewed `override ... exclude where ... because`**. A project whose tenant tables live in particular schemas excludes the others (`exclude where schema == "audit"`) or copies `preset.siv` into its own binder with a different `tenant_tables` filter (for example `where schema in ["app"]`) instead of importing the preset. The rules that apply to every table (`data.primary_key`, `data.foreign_key_indexed`) still check excluded tables.

## Certification and what it does and does not cover

```bash
cp -r stdlib/rulesets/data /tmp/siv-data-l2 && siv certify /tmp/siv-data-l2   # L2 CERTIFIED, run on a copy
```

`l2/scenarios/` holds the author scenarios (one violation per rule in the negative ones); Z3 synthesizes further worlds and compares SQL with SMT. Certification covers the rule defaults: the `require_force: true` branch and a non-default `column_name` are covered by the end-to-end test `crates/siv-cli/tests/stdlib_data_rules.rs`, which runs the example project with those parameters.

A passing verdict means "no violation among the facts the extractor could see". The blind spots of `siv-extract-sql` (dynamic DDL in `DO`/function bodies, views and unparsed statements that fail the run, policy expressions that are text and not evaluated, ...) are listed in the Guarantee Report for every rule that reads its facts; none of these rules claims to cover them. Row-level-security rules only make sense for Postgres: MySQL and SQLite have no RLS.
