# Extractor package reference

An extractor converts selected inputs into facts that a binder can map to the rule vocabulary. The host starts the configured command, sends a JSON request on standard input and reads one JSON record per line from standard output.

## 1. Formal extractor package contract

Declare the package identity and version in `siv.extractor.toml`. The extractor section specifies the command, schema, cache scope, matching files and declared blind spots. Define entity and relation types in the schema. Keep diagnostic messages on standard error.

Every extractor requires a schema. The default path is `schema.siv` within the package. Set `schema` under `[extractor]` to use a different package-relative file. Include only metamodel declarations. Manual producers use the same format in [their own schema files](cli.md#manual-inputs-and-cache-lifetime).

The host validates emitted types, required fields, scalar types, enum variants and relation names before writing the batch. Only optional fields accept null. Use canonical relation names such as `network.Service.calls`. A short name such as `Service.calls` must be unique in that producer’s schema. Within a batch, a relation may precede its endpoints. References across scopes are resolved after assembly. A change to the schema can trigger re-extraction. Stored rows are checked before projection, including rows that would fail a binder filter.

When a relation refers to a type supplied by another producer, declare its endpoint signature in the schema and set `reference_types = ["network.Service"]` under `[extractor]`. Use the full canonical name. This producer can emit edges to that type but cannot emit its entities or supply a binding for them. Bind those entities from their actual producer. A different file within the same extractor is a separate scope of the same producer and needs no such declaration.

For builds with verifier governance, declare `dependencies` under `[extractor]`. Use `dependencies = []` for a self-contained extractor. List external helpers and lockfiles relative to the package, for example `dependencies = ["../shared", "../requirements.lock"]`. Keep these paths inside the repository. Their contents affect cache invalidation and governance. The packaged 0.1.1 CLI uses the earlier manifest format without this field.

The host provides the project root, cache scope, matched files and configured options. Process only the inputs for the current scope. Directory scope supports relationships across files in a target. Per-file scope is suitable for independent inputs.

## 2. Distribution and trust

Configure each standalone extractor declared in `siv/deps.toml` under the same alias in `siv/runtime.toml`. A missing runtime table blocks `siv verify` and `siv run` before binding. Locally discovered and bundled packages remain inactive until their runtime table is present.

| Source | Runtime table example |
| --- | --- |
| Standalone dependency named `db` | `[extractors.db]` |
| Directory `siv/extractors/search` | `[extractors.search]` |
| Extractor `sql` bundled in ruleset `checks` | `[extractors."checks/sql"]` |

Review the command and its dependencies before setting `trusted = true` in that table. This setting is required for Git packages, packages whose directory or manifest resolves outside the project or into `.siv/git-cache`, and extractors bundled in external rulesets. Linking an external package under `siv/extractors/` keeps it external. You can use `siv verify` to analyze the rules without launching extractors.

When upgrading, review previously active symlinks. If a linked package resolves externally, explicitly authorize its alias or vendor the reviewed package inside the project. The setting `trusted = true` authorizes local code execution. The process can access files with the invoking user's permissions. Limit inherited environment variables and configure time and memory limits.

## 3. Testing and certification

Include small, medium and large fixtures under `l2/fixtures/` with expected facts. Include at least one cross-file relationship if the extractor uses `per_target`. Run `siv test-l2` for the package and check coverage on a project with known violations.

Regenerate derived inputs such as SCIP indexes whenever the source changes. Bump `package.version` when behavior changes because of an external dependency outside the cache key, such as a shared library. A local `siv run --invalidate-cache` refreshes only that project’s cache.


## Migrating cross-file extractors

Rename `cache_scope = "directory"` to `cache_scope = "per_target"`. The manifest and the stdin payload use the same spelling. The old value is rejected. Update vendored Python SDK copies, check custom payload parsers and rebuild Rust extractors with `CacheScope::PerTarget`. The standard SQL, Kubernetes and SCIP packages require matching host and extractor versions. Existing `per_file` manifests stay valid.

Each target is an independent unit. If a fact depends on several files, select all of them under one common target with a list such as `file_patterns = ["src/**/*.py", "config/**/*.toml"]` in the manifest. Changing one matching file re-extracts that entire target. If the files describe independent facts, use separate scopes and join those facts in a rule. A separate target does not become dirty merely because a neighboring target changed.
