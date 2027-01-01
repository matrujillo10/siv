# Extractor package reference

An extractor converts selected inputs into facts that a binder can map to the rule vocabulary. The host starts the configured command, sends a JSON request on standard input and reads one JSON record per line from standard output.

## 1. Formal extractor package contract

Declare the package identity and version in `siv.extractor.toml`. The extractor section specifies the command, schema, cache scope, matching files and declared blind spots. Define entity and relation types in the schema. Keep diagnostic messages on standard error.

Every extractor requires a schema. The default path is `schema.siv` within the package. Set `schema` under `[extractor]` to use a different package-relative file. Include only metamodel declarations. Manual producers use the same format in [their own schema files](cli.md#manual-inputs-and-cache-lifetime).

The host validates emitted types, required fields, scalar types, enum variants and relation names before writing the batch. Only optional fields accept null. Use canonical relation names such as `network.Service.calls`. A short name such as `Service.calls` must be unique in that producer’s schema. Within a batch, a relation may precede its endpoints. References across scopes are resolved after assembly. A change to the schema can trigger re-extraction. Stored rows are checked before projection, including rows that would fail a binder filter.

Choose a distinct entity ID namespace for each producer. For example, a file extractor might emit `service:orders` and a manual inventory might emit `inventory:orders`. If both producers mean the same entity, assign it to one of them and use a reference from the other. A manual producer and an automatic package with the same name still count as separate producers. An ID collision between them stops projection even when both payloads match.

When a relation refers to a type supplied by another producer, declare its endpoint signature in the schema and set `reference_types = ["network.Service"]` under `[extractor]`. Use the full canonical name. This producer can emit edges to that type but cannot emit its entities or supply a binding for them. Bind those entities from their actual producer. A reference to a fact from the same extractor needs no such declaration, even across scopes.

For builds with verifier governance, declare `dependencies` under `[extractor]`. Use `dependencies = []` for a self-contained extractor. List external helpers and lockfiles relative to the package, for example `dependencies = ["../shared", "../requirements.lock"]`. Keep these paths inside the repository. Their contents affect cache invalidation and governance. The packaged 0.1.1 CLI uses the earlier manifest format without this field.

The host provides the project root, cache scope, matched files and configured options. Process only the inputs for the current scope. Use `per_target` for cross-file analysis within a target. Use `per_file` for independent inputs.

## 2. Distribution and trust

Configure each standalone extractor declared in `siv/deps.toml` under the same alias in `siv/runtime.toml`. A missing runtime table blocks `siv check` and `siv run` before binding. Locally discovered and bundled packages remain inactive until their runtime table is present.

| Source | Runtime table example |
| --- | --- |
| Standalone dependency named `db` | `[extractors.db]` |
| Directory `siv/extractors/search` | `[extractors.search]` |
| Extractor `sql` bundled in ruleset `checks` | `[extractors."checks/sql"]` |

Review the command and its dependencies before setting `trusted = true` in that table. This setting is required for Git packages, packages whose directory or manifest resolves outside the project or into `.siv/git-cache`, and extractors bundled in external rulesets. Linking an external package under `siv/extractors/` keeps it external. You can use `siv check` to analyze the rules without launching extractors.

When upgrading, review previously active symlinks. If a linked package resolves externally, explicitly authorize its alias or vendor the reviewed package inside the project. The setting `trusted = true` authorizes local code execution. The process can access files with the invoking user's permissions. Limit inherited environment variables and configure time and memory limits.

### Environment inputs

SIV starts extractors with a filtered environment. For a project-specific input such as `JOB_MODE`, add its name to the extractor's table in `siv/runtime.toml`. This example fragment assumes an existing `jobs` extractor.

```toml
[extractors.jobs]
targets = ["src"]
pass_env = ["JOB_MODE"]
```

Set the value in the environment launching SIV. An unset name stays unset in the child. An empty string is a distinct input. List names only, one per entry. A setting under `[extractors.jobs.options]` becomes payload data and cannot make an environment variable visible.

- SIV automatically forwards and fingerprints `TZ`, `LANG`, `LANGUAGE`, `LC_*` and `SIV_*`. The operator override `SIV_SUBPROCESS_ENV_PASSTHROUGH` lists comma-separated names forwarded to every subprocess. Prefer a narrow `pass_env` for a single extractor.
- `PATH`, home, temporary directory and Windows startup variables support process launch. Their values are outside the default environment fingerprint. SIV hashes the executable it resolves. If your extractor also reads a startup variable as data, include its name in `pass_env`.
- Run `siv --format json run --profile` on a successful extraction. Compare `profile.extractors[].cache_env` with `cache_hits` and `scopes_extracted`. A launcher that sets `LC_CTYPE` differently can invalidate a scope even if its files are unchanged. Use the same locale settings in shell, hooks and CI when possible. The profile shows names and presence, so it cannot identify a changed value by itself.
- If an extractor fails, check its own diagnostics and the runtime table first. A missing input is one possible explanation. Never print sensitive values in errors or emitted facts. SIV can include extractor stderr in a failure report.

## 3. Testing and certification

Run `siv certify <extractor-package>`. SIV checks every immediate directory under `l2/fixtures/` in name order. Use descriptive names or the recommended `small`, `medium` and `large` convention. Each directory needs `expected.facts.jsonl`. Put source files under `input/` and fixture-specific options in a sibling `options.json` object. In a flat fixture, SIV excludes both metadata files before selection.

- The suite must select at least one input file across all fixtures. An individual fixture can select none. A fixture expecting zero facts can use an empty `expected.facts.jsonl`.
- Across matching fixtures, demonstrate each declared output type and relation. Declare types supplied by other producers in `reference_types`. Certification checks endpoint types when the entities are present in a fixture. Use `siv test --integration` in the consumer to check that every endpoint resolves after assembly.
- Use unique entity IDs throughout a fixture, including across files. Match `source_file` and `line` exactly on entities and relations. A missing location defaults to an empty path and line 0. A short relation name such as `Widget.links` matches its canonical spelling only when unambiguous in this schema.
- Inspect the first reported difference before updating expectations. JSON reports include `selected_files`, `coverage_gaps` and each fixture's `detail`. The `size` field contains the directory name. Check a consumer project with known violations separately.

Regenerate derived inputs such as SCIP indexes whenever the source changes. Bump `package.version` when behavior changes because of an external dependency outside the cache key, such as a shared library. A local `siv run --invalidate-cache` refreshes only that project’s cache.

## Temporal inputs

Use a temporal extractor when an invariant needs evidence from two snapshots. Set `temporal = true` and `cache_scope = "per_target"` in its `[extractor]` table. Configure [the comparison revision](cli.md#comparing-source-snapshots) in the consumer. The host runs the candidate extractor once per uncached target, with the same file patterns, options and schema for both snapshots. A local [cache hit](cli.md#extraction-cache-controls) requires matching inputs on both sides. Index runs and certification always extract afresh.

The request carries `project_root` and `previous_project_root`. Read the single target's `path` and `files` for the candidate and its nested `previous.path` and `previous.files` for the base. Use the provided lists even when a directory is absent. A deletion can have zero current files. An addition can have zero previous files. An empty side must produce no facts. The target must exist on at least one side. Only an explicitly optional target may select zero files on both sides.

Return JSON Lines. Each row labels one entity or relation with its snapshot. These illustrative rows pair a renamed function and report a change.

```jsonl
{"snapshot":"previous","fact":{"kind":"entity","type":"raw.Function","id":"old","attrs":{"complexity":15}}}
{"snapshot":"current","pair":{"previous_id":"old","modified":true},"fact":{"kind":"entity","type":"raw.Function","id":"new","attrs":{"complexity":12}}}
```

The extractor decides identity and semantic modification. Include `pair` on each matched current entity, even when its ID stayed the same. Omit it for an addition. Leave a deleted entity unpaired on the previous side. Pairings must be one-to-one between entities of the same type in one target. Multiple targets may report the same shared entity once each, provided the full facts and pairing metadata agree, including source locations. Select a common parent if functions can move between its subdirectories. Relations and previous entities cannot carry a pair. Report source locations relative to each side or use the supplied paths.

SIV validates and binds each model independently, then connects corresponding entities for [temporal rules](../spec/siv-language.md#temporal-rules). Use only temporal producers to populate any domain that a rule compares across snapshots. Other domains may use ordinary extractors. A previous-side relationship must resolve within that model. Ordinary current facts cannot supply a missing previous endpoint.

### Certifying temporal producers

Use `siv test <extractor-package>` for feedback and `siv certify <extractor-package>` for the complete suite. Both read paired fixtures without needing Git. Use the following layout for a rename case.

```text
l2/fixtures/rename/
  input/previous/before.fn
  input/current/after.fn
  expected.facts.jsonl
  options.json
```

Keep both input directories present. For an addition or deletion, an otherwise empty directory can contain a tracked marker that your file patterns ignore. The optional `options.json` applies to both snapshots. In `expected.facts.jsonl`, include the same labeled rows as the producer, including `pair` and `modified`. Source locations are relative to each side. Equal IDs may occur once per side. Omitting a pair explicitly models independent entities.

Counts include both sides. Only matching fixtures earn coverage for output types and relations. The suite needs at least one selected file. SIV repeats the fixture with the most selected files in two fresh roots, reversing creation order in one, and compares all facts and correspondences. Temporal replay is uncached.

## Migrating cross-file extractors

Rename `cache_scope = "directory"` to `cache_scope = "per_target"`. The manifest and the stdin payload use the same spelling. The old value is rejected. Update vendored Python SDK copies, check custom payload parsers and rebuild Rust extractors with `CacheScope::PerTarget`. The standard SQL, Kubernetes and SCIP packages require matching host and extractor versions. Existing `per_file` manifests stay valid.

Governance loads both revisions with the same CLI. If either revision still declares `directory`, the new CLI cannot evaluate the pair. Plan a separately authorized migration PR. Verify the base with its matching host and extractors, verify the candidate with the upgraded tools, and review their reports before switching CI. Resume ordinary governance comparisons once both revisions use the new spelling.

Each target is an independent unit. If a fact depends on several files, select all of them under one common target with a list such as `file_patterns = ["src/**/*.py", "config/**/*.toml"]` in the manifest. Changing one matching file re-extracts that entire target. If the files describe independent facts, use separate scopes and join those facts in a rule. A separate target does not become dirty merely because a neighboring target changed.
