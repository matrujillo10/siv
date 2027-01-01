# A first rule for a modular application

Assume the project requires controllers to import only their own service
among the dependencies observed here. Copy only `app/` and the reviewed
`extractor/` from the [Python layers example](../../../examples/python-layers)
into a **scratch project**. Use a source build with `siv govern` and run
`siv init` there. Keep `dependencies = []` in this extractor's manifest.
The `python-access` extractor supplies one
`py.Dependency` per tracked import with `layer: String`, `target: String`
and `same_module: Bool`. A dependency's source location points to the import.
Check those assumptions before using this example with another extractor.

## Create the rule package

Use [create-rule](../../create-rule/SKILL.md) for the policy. To reproduce
the worked example, copy its [complete package](../../create-rule/assets/controller-imports)
to `policy/` in the scratch project. The package already includes a metamodel,
manifest, repair guide and four L2 scenarios. Run from the scratch project.

```bash
siv test policy --rule arch.controller_imports
siv --project policy check --strict
siv certify policy
```

Expect two permitted cases (own service, service to database) and two
rejected cases (another feature’s service, own database). These exercise
the abstract rule. The import checks below also exercise the extractor
and binder. The existing extractor supplies all three fields, so this
example skips `create-extractor`.

## Connect facts and policy

These snippets describe a fresh project. Merge entries into existing
sections in a real consumer. Keep its existing solver settings and names.

`siv/deps.toml`

```toml
[rulesets]
boundary = { path = "../policy" }

[extractors]
python-access = { path = "../extractor" }
```

Append to `siv/runtime.toml`

```toml
[extractors.python-access]
targets = ["app"]
```

`siv/binder.siv`

```text
binder starter {
  bind imports: py.Dependency as Layers.Dependency
}
```

`siv/ruleset.siv`

```text
ruleset starter {
  use arch.controller_imports
}
```

## Verify the boundary

With SIV, Python 3.10+ and Z3 available, run from the scratch root.

```bash
siv check --strict
siv run --static
siv facts --stats
siv binder --resolved
```

Expect `[PASS] arch.controller_imports` with **2 entities**. The ten raw
dependencies in `facts --stats` include other callers. The rule's `when`
limits coverage to controller imports. A count alone cannot identify files.
Add a forbidden import separately to each controller, check the reported
path and restore the file. Try these changes one at a time in
`app/sites/controller.py` and rerun the static check each time.

| Import | Expected behavior |
| --- | --- |
| `from app.sites.service import site_name` | Allowed |
| `from app.users.service import user_profile` | Fails `arch.controller_imports` at the import |
| `from app.sites.db.queries import find_site` | Fails even within the feature |
| `from app.users.db.queries import find_user` | Fails across features |
| `importlib.import_module("app.users.db.queries")` | Outside this extractor's import model |

The sample tracks absolute `app` imports and selected HTTP packages. It
does not establish runtime call paths or cover arbitrary libraries. A clean
result for a dynamic import cannot justify a claim about that import. If
the project permits additional dependencies such as common utilities,
encode that decision explicitly before enabling the rule.

## Check that the rule still has subjects

In the scratch copy, rename both `app/sites/controller.py` and
`app/users/controller.py` to `handlers.py` in their respective directories.
The extractor now labels them `handlers`. Expect `PASS` with zero matching subjects, even though other imports still exist. Restore both
files. A partial rename can still leave a nonempty domain, so check the
expected count and locations too.

## Diagnose an empty binding

In the scratch project, restore the original controller and temporarily
replace the binding with this deliberately empty filter (a fragment of the binder).

```text
bind imports: py.Dependency where layer == "absent" as Layers.Dependency
```

Run `siv run`, then `siv facts --stats` and
`siv binder --resolved`. The sample still emits ten `py.Dependency`
entities. The filter projects none of them into `Layers.Dependency`, so
the rule passes with zero subjects. Restore the original
binding and rerun the pass and fail cases. This fix belongs in the
consumer binder. The extractor and rule can stay unchanged.

## Catch a broken binding

Save this as `siv/integration/controller.toml` in the scratch project.

```toml
[files]
"app/users/controller.py" = "from app.sites.service import site_name"

[expect]
"arch.controller_imports" = { fail = [["app/users/controller.py:Dependency:app.sites.service.site_name:1"]] }
```

Run `siv test --integration` with the original binder. The integration test
passes because it observes the exact forbidden import. Repeat with the empty
selection above. The test fails because the violation disappeared. Restore
the original binding before continuing.
