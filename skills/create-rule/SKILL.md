---
name: create-rule
description: >-
  Turn a specified invariant, policy or acceptance criteria into a reusable
  SIV rule or ruleset package with a typed model, repair guidance and L2
  tests. Use for authoring and extending rules, even without a consumer repo.
  For wiring an existing rule into a project, use apply-rule.
---

# From a specification to a tested SIV rule

## 1. Pin down the decision

Read the specification and existing rules. Write the invariant in one
sentence. Identify the subjects, scope, conditions, permitted cases and
what uniquely identifies one violation. Give a concrete pass and fail that
differ in one relevant fact. Resolve ambiguity that would flip a verdict
before enabling anything. In read-only mode, return a proposed package
and tests inline without writing files or running commands.

**Try a refactor.** Would renaming a feature or adding a third one force a
policy edit while the decision stays the same? Prefer one rule over roles
and relationships. For example, bind paths to “controller”, “service” and
“same module” so new features inherit the boundary. Keep names the spec
actually mandates. Show the user which edit this design avoids.

**Test the property.** Pair a harmless lookalike with a violation that
evades a syntax check. Identify which facts distinguish them.

### When a requirement compares two revisions

Write the ordinary limit separately from a temporal obligation. For a
function that improved from 15 to 12, a fixed ceiling of 15 cannot detect
a rise to 13. Use `allow baseline when f.complexity <= baseline.f.complexity`
only on the ordinary rule. Declare the comparison as a `temporal rule`,
guard a read of `previous.f.complexity` with `exists(previous.f)`, and
decide what a newly added function should satisfy. Standing exceptions
and baselines cannot waive a temporal obligation.

Include a passing pair, a regression, a recovery, and the case where the
function previously met the limit. Assert both rules separately in the
shared scenario. Keep both rules even if the raw limit logically implies
the progress check. The limit can be baselined, so `check --strict` cannot
use it to prove the progress check redundant. Certification uses the raw limit. Verify the governed
result separately against a real Git base. The complete example lives in
`examples/field/python-complexity` in the SIV source tree.

## 2. Build the package

Leave baselining disabled unless the author explicitly wants to allow reviewed legacy violations.
In that case add `allow baseline` alongside `summary` in the rule body. Removing permission
later requires reviewing and removing any committed baseline for that rule.

Extend the appropriate ruleset when possible. Preserve names, parameters,
existing scenarios and unrelated files. For a new package, use the
[controller imports example](assets/controller-imports) as a complete layout.
Check the [language specification](../../docs/spec/siv-language.md) for
parameters, relations, subsets and graph predicates.

- **Model** — In `metamodel.siv`, reuse existing types and add only the entities,
  attributes and relations the decision needs. Document units, optional
  values, relation direction and stable identity requirements. Distinguish
  an absent observation from a known negative.
- **Rule** — Write `rules/<name>.siv` with a stable qualified name, model,
  summary, docs path and invariant. Put applicability in `for` and `when`
  (or a typed subset). Put ordinary obligations in `assert` or `forbid`.
  Hiding a role filter in `assert` counts unrelated entities toward coverage
  and can mask an empty domain when reviewing coverage and governance.
  Keep repository paths and concrete layer names configurable where they
  vary. If the language cannot express the requirement, explain the gap.
- **External checks** — For an agreed external check, declare a separate
  [`opaque rule`](assets/opaque-timeout.siv) with `summary`, `reason` and
  `docs`. Omit the invariant and parameters. Point a `programmatic` (WASM)
  or `formal` (command) backend in the same package at that rule. Remove
  legacy `error_direction`. Assert both passing and failing outcomes for
  the rule. Each backend must match both to earn `empirical`. The
  [timeout example](../../examples/golden-set/packages/timeout-chain/backends/wasm-timeout-checker/README.md)
  exercises the opaque variant in a temporary copy.
- **Population and scaling** — Use `assert exists(Test)` for a required
  population. Use `exists t: Test where ...` when the witness must satisfy
  a condition. For a configurable ratio, put the `Int` parameter on the
  left of `*`, as in `count(t: Test) <= limit * count(j: Job)`.
- **Shared scalar checks** — Use positional `String`, `Int` and `Bool`
  arguments, such as `predicate read(m: String) = m in ["GET", "HEAD"]`.
  For an optional attribute, choose `when has(r.method)` to limit the
  population or `assert has(r.method) and read(r.method)` to require the
  field. Include an absent-field case that distinguishes those policies.
- **Text** — Use `starts_with`, `ends_with` or `contains` for a literal or
  resolved rule parameter. For example, `when starts_with(c.name, "sdk-")`
  limits the rule to one family of crates. Test a near miss and a real
  member. Matching is case-sensitive. Patterns have no wildcards.
- **Quantifier scope** — Group each compound body, as in
  `exists t: Test where (t.enabled and t.passes)`. To combine the
  result with a separate condition, use
  `(exists t: Test where t.passes) or job.optional`.
  Test an empty domain and a witness satisfying only one condition.
- **Prohibition** — If every matching tuple violates policy, declare a
  `prohibition rule`. End the invariant after the selection. For example,
  `invariant { for d: Dependency when not d.same_module }` rejects cross-module
  dependencies. To ban the entire type, use `invariant { for d: Dependency }`.
  Omit `assert` and `forbid` in both forms.
- **Manifest** — Register the metamodel and rule files in `siv.ruleset.toml`.
  Supply representative `[l2.params."<rule-id>"]` values for parameters.
- **Repair guide** — In `docs/<name>.md`, show a violation, a fix, required
  evidence and limitations. Resolve a relative `docs` path from the directory
  containing `siv.ruleset.toml`. Check the guide exists in the published package.

## 3. Prove the rule catches the intended case

Use `l2/scenarios/*.siv` only for `scenario` declarations. Put metamodels,
predicates and rules in files listed in `siv.ruleset.toml` so the consumer
can load them without the test suite. Use `expect pass` for a clean
model or list explicit outcomes, for example
`expect { arch.controller_imports: fail }`. The same input may legitimately
violate multiple rules. Name every expected failure and add a passing example
for each rule. An unlisted violation blocks the suite. When migrating, move
every case, including authored mutants, to the shared directory. Remove
the retired directories and replace every bare `expect fail` with a map,
even for a single rule. Re-run the full certification.
For ordinary subject rules, include a passing scenario that exercises the
guard. Check that Z3 exercised it in a passing world too.
For prohibitions, show a passing scenario with zero matches and a failing
one with a matching tuple. Check that Z3 generated negative worlds.
Test an empty domain separately in the consumer.

With Z3 available, run from the consumer root when integrating a package.

```bash
pkg=./policy  # replace with the ruleset directory
siv test "$pkg" --rule arch.controller_imports  # replace with the full rule name
siv test "$pkg"
siv --project "$pkg" check --strict
siv certify "$pkg"
```

Run the first two commands for fast feedback without Z3. Check the
scenario names and expected outcomes. A focused test never certifies
the package. Use `certify` for a complete run after updating examples.

The positional path selects the package. The project supplies solver settings
and stores backend certificates in `.siv/cache/l2/`. Without a consumer, use
`siv --project "$(mktemp -d)" certify "$pkg"` for a standalone check and
repeat `siv certify "$pkg"` in each consumer that needs the certificate.

When reading Z3 results, check `positive_worlds_coverage_kind`. A `global`
aggregate can have positive worlds with no subject count. For a prohibition,
an empty matching set is required in a passing world. Check per-rule scenario
expectations separately.

Report the files, L0 outcome, scenario results, certification tier and
unresolved assumptions. Package tests alone cannot establish coverage in
a real project. Hand off the rule ID, parameters and required fact contract.
If integration is requested, use `create-extractor` for missing observations
and `apply-rule` for binding, activation, coverage and governance. Otherwise
leave consumer configuration untouched.
