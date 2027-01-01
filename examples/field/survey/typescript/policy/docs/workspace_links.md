# Repair a workspace link

If `@team/ui` lists `"@team/core": "workspace:^"` in `dependencies`,
the finding points to that entry in the UI manifest. Look for a package
named `@team/core` across the **selected manifests**. The directory name
can differ. Make sure the selection covers one workspace and includes
all providers before editing any package.

* **Missing or renamed** — include the omitted manifest or update the
  dependency key and corresponding imports to the intended name.
* **Duplicate** — check for a copied example or overlapping workspaces.
  Each required name must identify a single manifest.
* **Private or unversioned** — check the release plan. If the package
  ships independently, verify it has a release version and is meant to
  publish. For an internal build tool, remove the runtime dependency only
  after checking the built artifact. Keep private code private.

Run the policy again and verify the packed consumer in a clean install.
This rule models one release convention. A nonempty version need not
be valid semver. A version might already exist in the registry, and some
projects rewrite manifests during release. The check cannot establish
registry availability or the contents of a tarball.

Each package needs a name. The rule considers versioned, non-private
consumers and unbundled, required entries in `dependencies` using exactly
`workspace:*`, `workspace:^` or `workspace:~`. It skips optional overrides,
dev and peer declarations, alias and path forms, explicit ranges and
other protocols. It checks direct declarations at each consumer.
