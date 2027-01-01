# `siv-stdlib-code-preset`

Binder preset that maps the facts of [`siv-extract-scip`](../../scip/README.md) (`code.*`) to the
[`siv-stdlib-code`](../../rulesets/code/README.md) metamodel `CodeGraph`: the five entity types
(`Module`, `Namespace`, `ExternalModule`, `Type`, `Function`) and the seven relations the rules use
(`Namespace.contains`, `Module.imports`, `Module.imports_external`, `Module.defines_type`,
`Module.defines_function`, `Type.implements`, `Function.calls`).

```siv
binder app {
  import preset "siv-stdlib-code-preset"
}
```

Relations are bound under their canonical raw name (`bind relation code.Function.calls as ...`); the extractor
emits exactly that name. `code.Type.has_method`, `code.Function.overrides` and `code.Function.uses_type` are not bound (no rule reads
them); bind them in your own binder when your rules do. The bindings are unfiltered: every extracted entity is
classified. Keep entity bindings for both endpoints of each model relation. An override
that removes a required endpoint aborts projection. To restrict a rule to selected
functions while preserving all calls, bind a subset separately and quantify over it.
