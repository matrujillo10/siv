# `data.rls_enabled`

## Why this invariant exists
`CREATE POLICY` alone does nothing: a policy is only enforced on a table that also had `ALTER TABLE ... ENABLE ROW LEVEL SECURITY`. A migration that creates the policy and forgets (or later disables) the switch leaves every tenant's rows readable by every other tenant, and nothing fails. Table owners also bypass row-level security unless it is `FORCE`d, so an application that connects as the table owner is not isolated by `ENABLE` alone.

## What the rule checks
Every table classified as `Data.TenantScoped` has `rls_enabled == true`. With the parameter `require_force: true` it also requires `rls_forced == true` (`FORCE ROW LEVEL SECURITY`):

```
use data.rls_enabled(require_force: true)
```

The default is `false` because a team whose application connects as a role that does not own the tables is isolated without `FORCE`.

## Fixing a finding
`ALTER TABLE t ENABLE ROW LEVEL SECURITY;` (and `FORCE ROW LEVEL SECURITY` when `require_force` is set). The replayed final state counts: enabling it in a later migration fixes an earlier one. A table that is not tenant data is excluded in the binder (`override siv_stdlib_data.tenant_tables`), with a reason.

## What it cannot see
Only the table flags are checked, not whether the policies are correct (see `data.rls_has_policy` and the extractor's `using_expr`, which is text and not evaluated). Roles are not modelled: `BYPASSRLS` roles, superusers and `SECURITY DEFINER` functions are outside this rule. MySQL and SQLite have no row-level security: with those dialects every tenant table fails, which is accurate (there is none) but means the rule is not meant for them.
