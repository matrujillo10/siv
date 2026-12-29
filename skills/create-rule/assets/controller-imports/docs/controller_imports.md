# Controller imports

A Sites controller importing Users' service crosses a feature boundary.
Import Sites' service instead and let that service call Users' service.
Importing Sites' own database directly also violates the rule.

Supply one `Dependency` per observed feature import. Use a stable ID for
each import. Set `layer` from the caller, `target` from the imported layer
and `same_module` from the two feature identities. Controllers use the
literal `"controller"` and services use `"service"`.

The rule only covers observed dependencies. Missing or unresolved imports
need a coverage report. A service may call another feature under this rule.
