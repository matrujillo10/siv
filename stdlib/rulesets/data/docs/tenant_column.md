# `data.tenant_column`

## Why this invariant exists
In a shared-schema multi-tenant database the tenant column is the only thing that says whose row it is. A tenant table without it cannot be isolated by a policy or filtered by a query; one where it is nullable can hold rows that belong to nobody, which row-level security (`tenant_id = current_setting(...)`) silently hides from every tenant and from you.

## What the rule checks
Every table classified as `Data.TenantScoped` must have a column named `column_name` (parameter, default `tenant_id`) that is declared `NOT NULL` (or is part of the primary key). The column's name is compared as `siv-extract-sql` reports it: Postgres folds an unquoted identifier to lower case, so `Tenant_ID` is `tenant_id`.

```
use data.tenant_column(column_name: "org_id")
```

## Which tables are tenant-scoped
Not the rule's business: the binder decides. `siv-stdlib-data-preset` treats every table outside `pg_catalog` / `information_schema` as tenant-scoped, and the project writes down the exceptions with `override siv_stdlib_data.tenant_tables { exclude where ... because "..." }` (the tenant root table, shared reference data). A table that is excluded there is not checked by this rule.

## Fixing a finding
Add the column and backfill it, then `ALTER TABLE t ALTER COLUMN tenant_id SET NOT NULL`. If the table is not tenant data, exclude it in the binder with a reason.

## What it cannot see
The rule checks the declared schema: it does not know whether application code fills the column with the right tenant, and a `CHECK (tenant_id IS NOT NULL)` constraint is not interpreted (`siv-extract-sql` produces no entity for `CHECK`), so only `NOT NULL` counts. A column added by dynamic DDL inside a `DO` block or function body is a declared blind spot of the extractor and is not seen.
