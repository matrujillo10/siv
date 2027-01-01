"""Mark one provider private and check all affected, untouched consumers."""
import json
from pathlib import PurePosixPath

RULE = "npm.workspace_links"


def snapshot(rev, files, subjects, edited_subjects, provider, name, *consumers,
             roots=("packages/*",), exclude=()):
    hits = [(f"source/{path}/package.json#dependencies/{name}", line)
            for path, line in consumers]
    return {
        "rev": rev, "files": files, "subjects": subjects, "edited_subjects": edited_subjects,
        "roots": roots, "exclude": exclude, "provider": provider, "name": name,
        "hit": hits[0], "additional_hits": hits[1:],
    }


FIXTURE = snapshot(None, 4, 3, 3, "packages/core", "@demo/core",
                   ("packages/ui", 5), ("packages/cli", 6))

PROJECTS = {
    "babel/babel": snapshot(
        "746ae8e7960b060e475485ad8c7725f6c59a2c54", 157, 325, 323,
        "packages/babel-helpers", "@babel/helpers", ("packages/babel-core", 54)),
    "expo/expo": snapshot(
        "d902f0a46a889682af66b1e1c91fc211e3c963ba", 147, 133, 133,
        "packages/expo-font", "expo-font", ("packages/expo", 243),
        roots=("packages/*", "packages/@expo/*")),
    "facebook/docusaurus": snapshot(
        "bcf897286ce6c5a834f8735464f89c20532af552", 40, 171, 167,
        "packages/docusaurus-plugin-debug", "@docusaurus/plugin-debug",
        ("packages/docusaurus-preset-classic", 26)),
    "jestjs/jest": snapshot(
        "b7433ba6f908c1e9d5466659bf484ee2bc3b3062", 55, 216, 210,
        "packages/jest-cli", "jest-cli", ("packages/jest", 21)),
    "nuxt/nuxt": snapshot(
        "8720ffc5b40f671583322472cfa5b943f85a9cdd", 12, 14, 14,
        "packages/schema", "@nuxt/schema", ("packages/nuxt", 90)),
    "pnpm/pnpm": snapshot(
        "aeb7bc0c3cf8ab55a3d5524d8abde7f1f3370128", 187, 866, 857,
        "worker", "@pnpm/worker", ("exec/build-modules", 47),
        ("exec/plugin-commands-rebuild", 60),
        roots=("*", "*/*", "pnpm/artifacts/*"),
        exclude=("__fixtures__/*", "__utils__/build-artifacts")),
    "radix-ui/primitives": snapshot(
        "c86dc05ec93f24ef1a1475d551124abd7335365a", 64, 305, 305,
        "packages/react/use-previous", "@radix-ui/react-use-previous",
        ("packages/react/navigation-menu", 50), roots=("packages/*/*",)),
    "storybookjs/storybook": snapshot(
        "a1617d02954bf317f698838ce85a074c2610a45f", 49, 45, 45,
        "code/renderers/vue3", "@storybook/vue3", ("code/frameworks/vue3-vite", 53),
        roots=("code/core", "code/*/*")),
    "TanStack/query": snapshot(
        "3412fe3f76f9b7915cf3477427fd3e3f4b059e13", 28, 25, 24,
        "packages/query-devtools", "@tanstack/query-devtools",
        ("packages/react-query-devtools", 73), ("packages/angular-query-devtools", 90),
        ("packages/preact-query-devtools", 73), ("packages/solid-query-devtools", 71),
        ("packages/svelte-query-devtools", 58), ("packages/vue-query-devtools", 51)),
    "typescript-eslint/typescript-eslint": snapshot(
        "cfc69c9b431855ffd3e66d5b55550276a4e2b4f1", 19, 32, 30,
        "packages/project-service", "@typescript-eslint/project-service",
        ("packages/typescript-estree", 57)),
    "vercel/next.js": snapshot(
        "b2d8f971ad37c77e5522db419c5b1cc379320061", 21, 2, 2,
        "packages/next-env", "@next/env", ("packages/next", 114)),
    "vitest-dev/vitest": snapshot(
        "6d97ff3ac50fc00a3887efaf8387c33e9a27b44e", 14, 14, 13,
        "packages/ui", "@vitest/ui", ("packages/browser", 81)),
    "vuejs/core": snapshot(
        "0c2f8ee9c670dc13819e970dd80ad45abd231d58", 17, 23, 21,
        "packages/runtime-core", "@vue/runtime-core", ("packages/runtime-dom", 53),
        roots=("packages/*", "packages-private/*")),
    "yarnpkg/berry": snapshot(
        "195744d1cae6ff97a12374f0d8c1694f6b7ef8a5", 45, 92, 92,
        "packages/yarnpkg-extensions", "@yarnpkg/extensions", ("packages/plugin-compat", 15)),
}


def include(case, path):
    # Absolute patterns anchor the directory selection to the archive root.
    file = PurePosixPath("/", path)
    return (file.name == "package.json"
            and any(file.parent.match("/" + p) for p in case["roots"])
            and not any(file.parent.match("/" + p) for p in case["exclude"]))


def mutate(case, source):
    path = source / case["provider"] / "package.json"
    data = path.read_bytes()
    obj = json.loads(data)
    if obj.get("name") != case["name"] or "private" in obj or not obj.get("version"):
        raise AssertionError(f"Unexpected provider in {path}")
    edited = data.replace(b"{", b'{\n  "private": true,', 1)
    if json.loads(edited) != {**obj, "private": True}:
        raise AssertionError(f"Expected to change only private in {path}")
    path.write_bytes(edited)
    return case["hit"]
