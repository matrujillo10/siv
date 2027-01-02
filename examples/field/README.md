# Verify a design choice on a real codebase

The production case study describes one team's setup. The open source
walkthroughs use pinned snapshots with policies written here. They make
no claim that upstream runs SIV.

**Start with a question.**

- [How does a production team use SIV?](production/README.md)
  Follow 210 rules from 14 packages in an 11,549-file monorepo. Try
  nine of the patterns together on a public photo gallery. Watch a Git
  hook and a clean CI checkout catch an edit hidden by an unstaged fix.
- [Which check could I use this week?](survey/README.md)
  Choose from five rules tried on 49 open source projects. See the
  [measurements](survey/results.md) and run the same one-file edits.
- [Would it have caught a real issue?](survey/history.md)
  Compare 11 real fixes with their parents. Check a [Django N+1 query](survey/django/README.md),
  a [Kubernetes disruption budget](survey/etcd/README.md) or a missing worker import.
  Each run links the commit and reports selected files, violations and wall time.
- For individual API, architecture and regression checks, choose a
  walkthrough below.

| Example | What the pinned project exercises | Change that must fail |
|---|---|---|
| [chi · Go](go/README.md) | 18 imports outside the middleware package in the selected tree | Add a blank import that registers profiling handlers in the core router |
| [HttpRouter · temporal Go](go-api/README.md) | 13 public router methods, three accepted argument counts | Replace a named callback type with a plain function of the same shape |
| [Express · JavaScript](javascript/README.md) | 31 literal runtime loads checked against 27 production declarations | Load a dependency present only in devDependencies |
| [Starlette · Python](python/README.md) | 12 middleware wrappers selected across 13 files | Swap the receiver and sender parameters |
| [Starlette and Flask · temporal Python](python-api/README.md) | Public module signatures across two Git snapshots | Stage a required keyword argument while the local fix is still unstaged |
| [Python · complexity](python-complexity/README.md) | Starlette’s route compiler scores 15 against a limit of 10 | Raise an accepted score above its recorded ceiling or undo a previous improvement |

## Select the source CLI

Use a source checkout, Python 3.12 and Z3. Add Go 1.20+ for the Go drivers or Node.js 22
and npm for Express. Build at the SIV repository root. The drivers invoke `siv` by name from temporary
projects. Keep this checkout’s CLI first on PATH, even if you installed the
0.1.1 package. That release predates these examples.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-sql -p siv-extract-k8s
export PATH="$PWD/target/debug:$PATH"
siv --version
git rev-parse HEAD
```

The version should include the Git revision printed by the last command.
If it only says `siv 0.1.1`, check `command -v siv` before running a driver.

## Try one

```bash
python3 examples/field/python/run.py
```

This runs a small local fixture. Each guide links its exact upstream revision
and gives commands to check the snapshots. The drivers copy only the
inputs they need into temporary projects. They check the policy, certify the
extractor and rule, and compare verdicts, locations and coverage before and
after an edit. A successful driver run means SIV also caught the planted fault.
The JavaScript driver installs the locked parser with npm scripts disabled.

Use the policy that matches your dependency structure. The middleware and chi
examples read one file at a time. The API and complexity examples pair two versions of a
whole target and check both the index and working tree. The JavaScript example uses one target
because a manifest edit can change the verdict for untouched source files.
