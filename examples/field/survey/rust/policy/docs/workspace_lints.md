# Choose lint settings for each workspace package

A root `[workspace.lints.rust]` table can set `unused_qualifications = "warn"`.
Adding `edition.workspace = true` under a package's `[package]` inherits its
edition only. A package with no top-level `[lints]` table still misses the
workspace lint settings. To inherit them, add this to its Cargo.toml.

```toml
[lints]
workspace = true
```

Check for intentional local settings first. By default, a local table such
as `[lints.rust]` or an explicit empty `[lints]` also satisfies the rule.
Document why the package opts out. For uniform inheritance, activate
`use cargo.workspace_lints(allow_local: false)`. Review each local table
before replacing it. Cargo disallows mixing inheritance with local overrides.

Bind one `Workspace.Member` per selected manifest. `workspace_lints` records
whether the root declares the shared table. `lint_table` records the member's
own table as `Missing`, `Inherited`, `Local` or `Empty`. Each finding names
the manifest at line 1. Check the workspace member list and exclusions
before assuming all expected packages were selected. A workspace with no
shared table has no subjects. The rule checks declarations only. Run your
usual Cargo and Clippy checks to see which diagnostics actually fire.
