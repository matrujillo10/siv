# `data.rls_has_policy`

## Why this invariant exists
A table with row-level security enabled and no policy denies every row to every role that is subject to it. The usual outcome is not a safe default but an outage that gets "fixed" by disabling row-level security. A tenant table that has no policy and no row-level security is simply not isolated. Either way the schema is missing the rule that says which tenant sees which rows.

## What the rule checks
Every table classified as `Data.TenantScoped` has at least one policy (`CREATE POLICY`, in the final replayed state). It does not look inside the policy: `using_expr` and `check_expr` are text that the extractor does not evaluate. Combine it with `data.rls_enabled`, which checks that the policies are actually enforced.

## Fixing a finding
Add a policy, for example `CREATE POLICY tenant_isolation ON t USING (tenant_id = current_setting('app.tenant_id')::uuid)`. A table that is not tenant data is excluded in the binder, with a reason.

## What it cannot see
That the policy filters on the tenant column, covers every command (`FOR ALL` vs `FOR SELECT` only) or applies to the application's role. Those need the policy expression to be understood, which `siv-extract-sql` leaves to the reader (declared blind spot).
