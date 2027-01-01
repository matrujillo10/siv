# Check that workspace dependencies can ship together

The [Vue release workflow](https://github.com/vuejs/core/blob/0c2f8ee9c670dc13819e970dd80ad45abd231d58/.github/workflows/release.yml#L43-L46)
[runs a script](https://github.com/vuejs/core/blob/0c2f8ee9c670dc13819e970dd80ad45abd231d58/scripts/release.js#L72-L90)
that excludes private packages and publishes `vue` last so matching internal
packages are available. Imagine marking `@vue/runtime-core` private. Local
workspace links can still work, but the script would skip a package
[required by `@vue/runtime-dom`](https://github.com/vuejs/core/blob/0c2f8ee9c670dc13819e970dd80ad45abd231d58/packages/runtime-dom/package.json#L51-L56).

[The rule](policy/rules/workspace_links.siv) checks each required, unbundled
`dependencies` entry with the exact specifier `workspace:*`, `workspace:^`
or `workspace:~` in a versioned, non-private package. **Exactly one selected
manifest must have the dependency’s name. It must have a version and
must allow publication.** All selected manifests must be named.

See [a real installation fix](../history.md#a-workspace-link-works-locally-and-fails-at-installation).
The same rule identified both private dependencies that Evervault removed
from a published package's runtime requirements.

* [Yarn](https://github.com/yarnpkg/berry/blob/195744d1cae6ff97a12374f0d8c1694f6b7ef8a5/packages/docusaurus/docs/features/workspaces.mdx#L56-L73)
  and [pnpm](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/pkg-manifest/exportable-manifest/src/index.ts#L127-L143)
  replace these shorthands with versions or ranges when publishing.
* [Yarn rejects private and unversioned packages](https://github.com/yarnpkg/berry/blob/195744d1cae6ff97a12374f0d8c1694f6b7ef8a5/packages/plugin-npm-cli/sources/commands/npm/publish.ts#L71-L77).
  [pnpm skips them in recursive publication](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/releasing/plugin-commands-publishing/src/recursivePublish.ts#L77-L85).

## Run it

Use the [source CLI](../../README.md#select-the-source-cli), Z3 and Python
3.12. Run from the SIV repository root. The first two commands are offline.
The other two stream GitHub archives and retain only selected manifests
in temporary directories. No package installation or upstream scripts run.

```bash
python3 examples/field/survey/run.py typescript
siv --project examples/field/survey/typescript test --integration
python3 examples/field/survey/run.py typescript --repo TanStack/query
python3 examples/field/survey/run.py typescript --all --json
```

The [local fixture](fixture/packages) starts with three applicable links.
The driver adds `"private": true` to [core](fixture/packages/core/package.json).
SIV points to both untouched consumers, [ui](fixture/packages/ui/package.json)
at line 5 and [cli](fixture/packages/cli/package.json) at line 6. The private
[helper](fixture/packages/helpers/package.json) also uses core. Its link
stays outside the rule.

The [extractor](extractor/extract.py) reads each file independently with
Python’s JSON decoder. It emits manifests, dependency entries and their
ownership. SIV joins those facts by package name. Renaming a directory
preserves resolution. Renaming the package inside it can break every
consumer. The [integration cases](siv/integration) cover missing, ambiguous,
unversioned and private targets, allowed lookalikes and an empty domain.

## Results on pinned snapshots

All 14 original selections passed. The [cases](case.py) pin the file and
subject counts, affected consumers and exact lines. Links in the first
column show the provider edited in a disposable copy. The last column
shows one unchanged consumer. Counts refer to declarations, so making a
provider private also removes its own outgoing links from the population.

| Project | Manifests | Links before | Links after | New findings | Example consumer |
|---|---:|---:|---:|---:|---|
| [Babel](https://github.com/babel/babel/blob/746ae8e7960b060e475485ad8c7725f6c59a2c54/packages/babel-helpers/package.json#L1-L3) | 157 | 325 | 323 | 1 | [babel-core](https://github.com/babel/babel/blob/746ae8e7960b060e475485ad8c7725f6c59a2c54/packages/babel-core/package.json#L54) |
| [Expo](https://github.com/expo/expo/blob/d902f0a46a889682af66b1e1c91fc211e3c963ba/packages/expo-font/package.json#L1-L3) | 147 | 133 | 133 | 1 | [expo](https://github.com/expo/expo/blob/d902f0a46a889682af66b1e1c91fc211e3c963ba/packages/expo/package.json#L243) |
| [Docusaurus](https://github.com/facebook/docusaurus/blob/bcf897286ce6c5a834f8735464f89c20532af552/packages/docusaurus-plugin-debug/package.json#L1-L3) | 40 | 171 | 167 | 1 | [preset-classic](https://github.com/facebook/docusaurus/blob/bcf897286ce6c5a834f8735464f89c20532af552/packages/docusaurus-preset-classic/package.json#L26) |
| [Jest](https://github.com/jestjs/jest/blob/b7433ba6f908c1e9d5466659bf484ee2bc3b3062/packages/jest-cli/package.json#L1-L3) | 55 | 216 | 210 | 1 | [jest](https://github.com/jestjs/jest/blob/b7433ba6f908c1e9d5466659bf484ee2bc3b3062/packages/jest/package.json#L21) |
| [Nuxt](https://github.com/nuxt/nuxt/blob/8720ffc5b40f671583322472cfa5b943f85a9cdd/packages/schema/package.json#L1-L3) | 12 | 14 | 14 | 1 | [nuxt](https://github.com/nuxt/nuxt/blob/8720ffc5b40f671583322472cfa5b943f85a9cdd/packages/nuxt/package.json#L90) |
| [pnpm](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/worker/package.json#L1-L3) | 187 | 866 | 857 | 2 | [build-modules](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/exec/build-modules/package.json#L47) |
| [Radix](https://github.com/radix-ui/primitives/blob/c86dc05ec93f24ef1a1475d551124abd7335365a/packages/react/use-previous/package.json#L1-L3) | 64 | 305 | 305 | 1 | [navigation-menu](https://github.com/radix-ui/primitives/blob/c86dc05ec93f24ef1a1475d551124abd7335365a/packages/react/navigation-menu/package.json#L50) |
| [Storybook](https://github.com/storybookjs/storybook/blob/a1617d02954bf317f698838ce85a074c2610a45f/code/renderers/vue3/package.json#L1-L3) | 49 | 45 | 45 | 1 | [vue3-vite](https://github.com/storybookjs/storybook/blob/a1617d02954bf317f698838ce85a074c2610a45f/code/frameworks/vue3-vite/package.json#L53) |
| [TanStack Query](https://github.com/TanStack/query/blob/3412fe3f76f9b7915cf3477427fd3e3f4b059e13/packages/query-devtools/package.json#L1-L3) | 28 | 25 | 24 | 6 | [react-query-devtools](https://github.com/TanStack/query/blob/3412fe3f76f9b7915cf3477427fd3e3f4b059e13/packages/react-query-devtools/package.json#L73) |
| [typescript-eslint](https://github.com/typescript-eslint/typescript-eslint/blob/cfc69c9b431855ffd3e66d5b55550276a4e2b4f1/packages/project-service/package.json#L1-L3) | 19 | 32 | 30 | 1 | [typescript-estree](https://github.com/typescript-eslint/typescript-eslint/blob/cfc69c9b431855ffd3e66d5b55550276a4e2b4f1/packages/typescript-estree/package.json#L57) |
| [Next.js](https://github.com/vercel/next.js/blob/b2d8f971ad37c77e5522db419c5b1cc379320061/packages/next-env/package.json#L1-L3) | 21 | 2 | 2 | 1 | [next](https://github.com/vercel/next.js/blob/b2d8f971ad37c77e5522db419c5b1cc379320061/packages/next/package.json#L114) |
| [Vitest](https://github.com/vitest-dev/vitest/blob/6d97ff3ac50fc00a3887efaf8387c33e9a27b44e/packages/ui/package.json#L1-L3) | 14 | 14 | 13 | 1 | [browser](https://github.com/vitest-dev/vitest/blob/6d97ff3ac50fc00a3887efaf8387c33e9a27b44e/packages/browser/package.json#L81) |
| [Vue](https://github.com/vuejs/core/blob/0c2f8ee9c670dc13819e970dd80ad45abd231d58/packages/runtime-core/package.json#L1-L3) | 17 | 23 | 21 | 1 | [runtime-dom](https://github.com/vuejs/core/blob/0c2f8ee9c670dc13819e970dd80ad45abd231d58/packages/runtime-dom/package.json#L53) |
| [Yarn](https://github.com/yarnpkg/berry/blob/195744d1cae6ff97a12374f0d8c1694f6b7ef8a5/packages/yarnpkg-extensions/package.json#L1-L3) | 45 | 92 | 92 | 1 | [plugin-compat](https://github.com/yarnpkg/berry/blob/195744d1cae6ff97a12374f0d8c1694f6b7ef8a5/packages/plugin-compat/package.json#L15) |
| **Total** | **855** | **2,263** | **2,236** | **20** | |

The 2,263 links came from 580 consumer manifests. They included 1,704
`workspace:*`, 489 `workspace:^` and 70 `workspace:~` declarations.
Warm runs extracted zero files. Each edit and restoration re-extracted
one file. Every uncached edit agreed with the incremental result, and
each restoration recovered the original verdict and subject count.

## Avoid misleading findings

**Check selection first.** Supply one workspace with all required providers.
The driver takes `packages/*/package.json` by default, with the extra or
alternative roots in [case.py](case.py). This selects libraries within the
repositories and skips most applications, tests and examples. It does
not interpret a package manager’s workspace globs. In a separate run,
omitting [pnpm’s explicitly listed worker](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/pnpm-workspace.yaml#L44-L49)
made both `build-modules` and [the rebuild plugin](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/exec/plugin-commands-rebuild/package.json#L60)
fail. Restoring the file cleared both false positives.

**Keep private build tools in scope only where appropriate.** A separate
manifest count found 191 shorthand links from release candidates to
private packages in `devDependencies`. For example, [React Query](https://github.com/TanStack/query/blob/3412fe3f76f9b7915cf3477427fd3e3f4b059e13/packages/react-query/package.json#L58-L63)
uses [private test utilities](https://github.com/TanStack/query/blob/3412fe3f76f9b7915cf3477427fd3e3f4b059e13/packages/query-test-utils/package.json#L1-L6).
The rule deliberately excludes dev, peer, optional and bundled dependencies.

**Check the release process.** The policy skips [explicit version ranges](https://github.com/expo/expo/blob/d902f0a46a889682af66b1e1c91fc211e3c963ba/packages/expo-app-intents/package.json#L51-L54),
[aliases and relative paths](https://github.com/pnpm/pnpm/blob/aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128/pkg-manifest/exportable-manifest/test/index.test.ts#L89-L102).
It checks nonempty version strings and the manifest’s `private` flag.
A registry may already have a usable version, and release tooling can
rewrite dependencies. A self-reference or a nonempty but malformed version
can pass. No registry lookup, semver check or package build runs here.
See the [repair guide](policy/docs/workspace_links.md).
