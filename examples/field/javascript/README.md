# Check CommonJS runtime imports against package.json

This example tests a proposed packaging policy on [Express 5.1.0](https://github.com/expressjs/express/tree/cd7d4397c398a3f3ecadeaf9ef6ac1377bd414c4). A package loaded from production code should remain available after an install that omits development dependencies. The policy belongs to this example. Express has no obligation to adopt it.

## Reproduce the check

[Build this checkout’s CLI and put it first on PATH](../README.md#select-the-source-cli).

Use a current source build of `siv`, Z3, Node.js 22 or 24, npm and Python 3.10+. Run the synthetic case from the SIV repository root. It should find one development-only dependency, `test-kit`, on line 8 of `source/lib/math.js`. The driver exits 0 when SIV detects that expected violation.

```bash
python3 examples/field/javascript/run.py
```

To exercise a real package, use Git and a spare directory for the checkout.

```bash
git clone --branch v5.1.0 --depth 1 https://github.com/expressjs/express.git /tmp/express-siv
python3 examples/field/javascript/run.py --express /tmp/express-siv
```

The script exports `package.json`, `index.js` and `lib/` from commit `cd7d4397c398a3f3ecadeaf9ef6ac1377bd414c4` into a temporary project. It leaves the checkout unchanged. It uses npm to install the extractor's locked Acorn parser with lifecycle scripts disabled. npm needs registry access or the cached Acorn tarball. It never installs Express dependencies or executes Express code.

The script requires `siv check --strict`, `siv certify policy` and `siv certify extractor` to succeed. Then it checks JSON output and process exit codes from `siv --format json run --profile`.

| Scratch project | Loads evaluated | Facts | Cache hits | Expected result |
|---|---:|---:|---:|---|
| Original eight files | 31 | 58 | 0 | PASS, exit 0 |
| Repeat unchanged | 31 | 58 | 1 | PASS, exit 0 |
| Append a literal load of `mocha` to `lib/view.js` | 32 | 59 | 0 | FAIL, exit 1, one finding at `source/lib/view.js:207` |
| Repeat with `--no-cache` | 32 | 59 | 0 | Same finding, exit 1 |
| Move `mocha` from development to runtime dependencies in the manifest only | 32 | 60 | 0 | PASS, exit 0 |

The mutation and repair demonstrate the rule. Keep test frameworks out of production code in a real project.

## How it works

The extractor parses JavaScript and emits one fact per literal third-party load site, including its file and line. A separate fact represents each entry of the root manifest's `dependencies`. The binder maps those facts into the rule vocabulary. The rule uses `exists` to find a declaration with the same package name. The project has one `per_target` scope, so editing either source or manifest refreshes both sets of facts.

The rule covers direct `require("name")` calls in `index.js` and `lib/**/*.js`. It reduces package subpaths to their root, handles scoped names, and skips relative and absolute paths, Node built-ins and package import maps. It ignores dynamic expressions such as Express's template engine loader, aliases, template literals and ESM imports. It cannot distinguish a shadowed `require` or prove reachability. It requires a direct runtime declaration even for optional or peer packages. It checks neither version compatibility nor installed packages. Use one package per project to keep unrelated declarations from satisfying the same rule.
