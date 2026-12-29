# Extractor package reference

An extractor converts selected inputs into facts that a binder can map to the rule vocabulary. The host starts the configured command, sends a JSON request on standard input and reads one JSON record per line from standard output.

## 1. Formal extractor package contract

Declare the package identity and version in `siv.extractor.toml`. The extractor section specifies the command, schema, cache scope, matching files and declared blind spots. Define entity and relation types in the schema. Keep diagnostic messages on standard error.

For builds with verifier governance, declare `dependencies` under `[extractor]`. Use `dependencies = []` for a self-contained extractor. List external helpers and lockfiles relative to the package, for example `dependencies = ["../shared", "../requirements.lock"]`. Keep these paths inside the repository. Their contents affect cache invalidation and governance. The packaged 0.1.1 CLI uses the earlier manifest format without this field.

The host provides the project root, cache scope, matched files and configured options. Process only the inputs for the current scope. Directory scope supports relationships across files in a target. Per-file scope is suitable for independent inputs.

## 2. Distribution and trust

Review the executable and its dependencies before enabling an extractor. Git dependencies and path dependencies outside the project repository require explicit trust in the corresponding `[extractors.<name>]` section of `siv/runtime.toml`. This also applies to extractors bundled in external rulesets.

The setting `trusted = true` authorizes local code execution. The process can access files with the invoking user's permissions. Limit inherited environment variables and configure time and memory limits.

## 3. Testing and certification

Include small, medium and large fixtures under `l2/fixtures/` with expected facts. Include at least one cross-file relationship if the extractor depends on directory scope. Run `siv test-l2` for the package and check coverage on a project with known violations.

Regenerate derived inputs such as SCIP indexes whenever the source changes. Use `siv run --no-cache` after changing a dependency that the executable cache key cannot track, such as a shared library.
