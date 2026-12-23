# `siv-stdlib-data-preset`

Binder preset that maps the raw facts of [`siv-extract-sql`](../../sql/README.md) (metamodel `sql`) onto the `Data` metamodel of [`siv-stdlib-data`](../../rulesets/data/README.md). Import it with `import preset "siv-stdlib-data-preset@0.1"` (the package must be listed under `[presets]` in `siv/deps.toml`).

| Binding (qualified name) | Raw type | Maps to |
|---|---|---|
| `siv_stdlib_data.tables` | every `sql.Table` | `Data.Table` |
| `siv_stdlib_data.tenant_tables` | every `sql.Table` outside `pg_catalog`, `information_schema` | `Data.TenantScoped` |
| `siv_stdlib_data.columns` | `sql.Column` | `Data.Column` |
| `siv_stdlib_data.policies` | `sql.Policy` | `Data.Policy` |
| `siv_stdlib_data.foreign_keys` | `sql.ForeignKey` | `Data.ForeignKey` |
| `bind relation sql.Table.columns` | | `Data.Table.has_column` |
| `bind relation sql.Table.policies` | | `Data.Table.has_policy` |

`unclassified sql.Table => fail`: a table that every binding left out would be invisible to all rules, so it fails the run instead.

`sql.Index` is not mapped (no rule needs it; `ForeignKey.indexed` and `Column.indexed` already summarise the indexes). The relation names are the **full canonical names** `siv-extract-sql` emits (`sql.Table.columns`); a short `Table.columns` binds nothing.

## Opting tables out of tenant scope

```
override siv_stdlib_data.tenant_tables {
  exclude where name in ["organizations", "countries"]
  because "organizations is the tenant root, countries is shared reference data"
}
```

The filter is evaluated on the raw `sql.Table` attributes (`schema`, `name`, `rls_enabled`, ...). A waiver for one table of a rule that applies to every table is an exception on the `tables` binding, with the table chosen in the `when` guard:

```
exceptions my_app {
  except data.primary_key
    for siv_stdlib_data.tables
    when name == "legacy_import"
    because "staging table truncated by the nightly import"
}
```

The binder `where` of an exception must equal the binding's own filter, so a per-table waiver is written with `when`, not `where`.
