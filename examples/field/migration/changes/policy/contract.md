# Review the interface and its guide together

The [extractor](../extractor/extract.py) pairs UTF-8 files by full path relative to
`features/`. The [rules](rules.siv) use the parent directory as the feature
key. Both findings point to the API file as a whole, at line 1.

* **Guide.** For a new `api.py` or a change to its public signatures, add or edit
  a nonblank sibling `guide.md`. For example, document `caption(photo, uppercase=True)`
  in `prints/guide.md`. The comparison collapses runs of whitespace and trims
  both ends. A single changed word can pass, so review the explanation and examples.
* **Ignores.** Fix the type mismatch or narrow the value before adding a
  suppression. Each current `api.py` may keep at most its own previous count.
  New modules start at zero. Replacing one ignore with another can pass.
  Only inline type ignores recognized by Python count. Standalone comments,
  strings and other lint directives are outside this budget.

Public signatures include the names, parameters, defaults, annotations, type
parameters and async status of direct, non-underscore functions. Reordering and
body edits do not count. Methods, decorators, exports and runtime behavior are
outside the comparison. Duplicate public definitions stop extraction. A [rename](../extractor/l2/fixtures/renamed/)
creates a new identity. Deleting a whole API file leaves no current subject.

[Set the comparison ref](../siv/runtime.toml) to the PR target and fetch enough
history to resolve its merge base. The driver advances a local `origin/main`
without a network connection. Neither rule accepts a standing exception or a
baseline. The previous revision supplies the allowance.
