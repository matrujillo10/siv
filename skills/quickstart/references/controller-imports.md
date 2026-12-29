# A first rule for a modular application

Assume the project requires controllers to import only their own service
among the dependencies observed here. Copy only `app/` and the reviewed
`extractor/` from the [Python layers example](https://github.com/matrujillo10/siv/tree/55c2719219f2519340eb66d61aea9e49b8a44128/examples/python-layers)
into a **scratch project**. Use a source build with `siv govern` and run
`siv init` there. Keep `dependencies = []` in this extractor's manifest.
The `python-access` extractor supplies one
`py.Dependency` per tracked import with `layer: String`, `target: String`
and `same_module: Bool`. A dependency's source location points to the import.
Check those assumptions before using this example with another extractor.

## Add the policy

`policy/siv.ruleset.toml`

```toml
[package]
name = "boundary"
version = "0.1.0"
description = "Feature controller imports"

[ruleset]
metamodel = "metamodel.siv"
rules = ["rules/controller_imports.siv"]
```

`policy/metamodel.siv`

```text
metamodel Layers {
  entity Dependency {
    layer: String
    target: String
    same_module: Bool
  }
}
```

`policy/rules/controller_imports.siv`

```text
rule arch.controller_imports on Layers {
  summary "Controllers import their own service"
  docs "./docs/controller_imports.md"

  invariant {
    for dep: Dependency
    assert dep.layer != "controller"
        or (dep.target == "service" and dep.same_module)
  }
}
```

`policy/docs/controller_imports.md`

```markdown
# Controller imports

Route feature work through the controller's own service. Move a controller's
direct dependency on another feature behind the local service. For example,
Sites' controller can import Sites' service, which can call Users' service.
```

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
siv verify --strict
siv run --static --strict-coverage
siv facts --stats
siv binder --resolved
```

Ensure both controllers contribute dependencies. Check one change at a
time in `app/sites/controller.py` and rerun the static check each time.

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
