# Example: the Data starter rules on a small multi-tenant SaaS

`db/migrations/` is the migration history of "Taskboard", a shared-schema multi-tenant app: organizations (the tenants), users, projects, tasks, invoices, API keys, an audit log, a shared `countries` table and an import staging table. `siv/` consumes the three `siv-stdlib` packages by path:

- [`stdlib/rulesets/data`](../../rulesets/data/README.md): the rules (`siv/ruleset.siv`; `data.rls_enabled` runs with `require_force: true`);
- [`stdlib/presets/data`](../../presets/data/README.md): the binder preset (`siv/binder.siv` imports it and excludes `organizations`, `countries` and `legacy_import` from tenant scope, with a reason);
- [`stdlib/sql`](../../sql/README.md) provides the extractor. Review the external package before using the `trusted = true` setting in `siv/runtime.toml`. Build `siv-extract-sql` beside `siv`.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-sql
export PATH="$PWD/target/debug:$PATH"
siv --project stdlib/examples/data check --strict
siv --project stdlib/examples/data run --static
```

## Intentional violations (7 findings, exit 1)

| Rule | Table | Why |
|---|---|---|
| `data.tenant_column` | `projects` | `tenant_id` is nullable |
| `data.tenant_column` | `tasks` | no tenant column (isolated only through `project_id`) |
| `data.rls_enabled` | `invoices` | a policy exists but `ENABLE ROW LEVEL SECURITY` was never run |
| `data.rls_enabled` | `api_keys` | enabled but not `FORCE`d (`require_force: true`) |
| `data.rls_has_policy` | `audit_log` | RLS enabled and forced, no policy |
| `data.primary_key` | `audit_log` | no primary key |
| `data.foreign_key_indexed` | `tasks_project_id_fkey` | no index starts with `project_id` |

`legacy_import` also has no primary key; `siv/exceptions.siv` waives it with a reason. A reported location is the statement that last defined the entity (for example the `ALTER TABLE ... ENABLE ROW LEVEL SECURITY`), not necessarily its `CREATE TABLE`.

`siv baseline freeze` accepts the seven findings; the next run is `BASELINED` with exit 0, and a new violation (say a table without a primary key) fails again. All of this is asserted by `crates/siv-cli/tests/stdlib_data_rules.rs`.
