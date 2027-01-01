---
name: apply-rule
description: >-
  Integrate, bind or debug a SIV rule in a consumer project. Map extractor
  facts to a metamodel, resolve presets and trace findings through code to
  identify real violations, false positives and missed cases.
---

# Apply a SIV rule

## 1. Define the violation

Read the policy, tests, exceptions and current invariant. State what is
forbidden, where and for how long. Cite the source. If the implementation
checks something else, explain the difference before changing the contract.
For a new invariant, use `create-rule` to author and test its package first.

## 2. Prove or disprove the assumption

Treat syntax as a lead. Trace each finding back to its origin and forward
to its effect. Record the `file:line` chain. Follow the same value or object
through aliases, wrappers, branches and cleanup, including errors. Look for
a safe case with the same syntax and a violation with different syntax.

**Example — `no-process-state`.** If request data must not survive a call,
trace the request to a write and check what still references it after return.

Illustrative Python fragment

```python
LABELS = {"ok": "OK"}

def remember(value, memo={}):
    alias = memo
    alias["last"] = value
```

Reading `LABELS` stores no request data. Calling `remember(req.payload)`
writes through an alias into a default dictionary shared across calls.
That proves retention. If the policy forbids *depending* on prior state,
also trace a later read of that key and its effect on the result.
Try the same write with cleanup in `finally`. Check exceptional exits and
remaining references before calling it safe. If lifetime is unknown,
report the missing evidence and suggest a fixture that would resolve it.

## 3. Encode the evidence

For read-only reviews, stop at a proposed change and test cases. Otherwise,
check the installed executable with `siv --version` and `siv --help`.
When `reference` is available, run `siv reference --format json` to check
the commands and flags this build accepts. Look up `siv test` in
`commands[].path` and check `arguments[].long` for `--integration` before
using it. For older releases use the subcommand's `--help` and matching
release guide. A version number alone may cover several revisions.

Run `siv --project <root> doctor --format json`. Check `stdlib_recommendations`,
installed tools and suggested configuration before adding an extractor.
Run `siv init` from the consumer root only for a new project. Review commands
and obtain approval before installs or new trust. Review external code before setting `trusted = true`. This includes Git packages, extractors under `.siv/git-cache`, links outside the project and extractors bundled in external packages.

Start with the [four configuration files](../discover-rules/references/controller-imports.md#connect-facts-and-policy).
Resolve local dependency paths relative to `siv/deps.toml`. In binder
filters, compare booleans explicitly (`where same_module == true`).
See the [language specification](../../docs/spec/siv-language.md) and
[CLI reference](../../docs/reference/cli.md).

- **Extract** facts with stable identities and locations. Check existing
  output first. Use syntax for declarations, resolved symbols for targets
  and dataflow for value origin and lifetime. For new or changed extractors,
  follow `create-extractor` and run `siv certify <package>`.
- **Bind** the extractor schema to the rule model in `siv/binder.siv`.
  Inspect `binder --resolved` for presets, filters and exclusions first.
  Check required fields, IDs and both endpoints of relations. Trace a
  representative raw fact through the binding to the rule. If facts exist
  but the domain is empty, inspect targets and filters before changing the
  extractor. Keep source, write and storage identities connected.
- **Activate** the package in `siv/deps.toml`, configure targets in
  `siv/runtime.toml` and enable the rule with its parameters in
  `siv/ruleset.siv`. Preserve unrelated bindings, exceptions, baselines
  and CI. Test the mapping with a known pass and a known violation.

## 4. Verify and report

Use `siv test <ruleset-dir> --rule <qualified-name>` for focused feedback
before changing a rule. The test leaves all existing certificates alone.
For custom backends, run `siv certify <ruleset-dir>` from the consumer
root so this project can find the certificate. Check the tier in the report.

From the consumer root, run the following checks.

```bash
siv check --strict
siv run --static
siv facts --stats
siv binder --resolved
```

Run `siv test --integration` when the consumer has `siv/integration/*.toml` cases.
With temporal extractors provide both `[files]` and `[previous_files]` in every
case. Use an empty current table to test deletion and an empty previous table
to test addition. The [paired example](../../examples/field/python-api/README.md)
checks exact function IDs without a Git dependency for fixture tests.
For a new binding, include an offending and a compliant input. Pin the expected
violating tuple when identities matter. The [controller example](../discover-rules/references/controller-imports.md)
checks a source fixture against an intentionally empty binding.
These tests evaluate the raw policy without applying project exceptions or baselines.

Test a direct violation, an indirect one, a similar safe case and an
unresolved path in isolated fixtures. Check the expected rule and line,
actual bound inputs and visible coverage gaps. Compare expected subjects
with the reported domain. A PASS with zero subjects can be intentional.
If you expect subjects, inspect target selections, producer schemas, bindings and
filters. A failed extractor aborts the run. Read every diagnostic in the failed
phase, correct the underlying issues and rerun before claiming success.
After extractor changes, compare cached and
`--no-cache` results, including a helper-only edit.

For each finding, locate the repair guide in its rule package. For example,
if `siv/deps.toml` points to `../policy` and the rule reports
`./docs/fix.md`, open `policy/docs/fix.md` from the project root. Keep
absolute URLs intact. Flag missing guides in the handoff.

Report `blind_spots` and the original verdict separately from your conclusion.
Check the L1 status and scope. This source build requires Z3 for `siv run`.
Read `l1_cache_hit`, the extractor counts, `projection_skipped` and each rule's
`cache_hit` separately in the profile. SIV can reuse a successful consistency
check and raw rule results. It reapplies project exceptions and baselines.
Use `check --strict` for the redundancy sweep. Report confirmed violations,
false positives, unresolved paths and skipped checks.
For a misleading verdict, show the team the smallest change to the facts,
binding or invariant that separates the two cases. A missing fact cannot
establish safety.

### When verifying a change over time

Use the project's configured comparison ref, or supply `siv run --against
origin/main` when that is the intended PR target. Confirm Git can resolve
the unique merge base. A shallow clone may need more history. For a pre-commit
check use `siv run --staged --against origin/main`. SIV reads the candidate
from the index, including the policy and baseline files. Record the resolved
base commit and candidate reported by SIV. Comparing the branch with itself
cannot establish how it changed from the target.

An ordinary `BASELINED` result can coexist with a failed temporal rule.
Inspect both. A recorded measurement stays fixed even after an improvement.
Use `baseline freeze` or `baseline prune` only for authorized debt maintenance.
A temporal project without a configured default also requires `--against`
for these commands. Review protected changes separately. Governance can replay
paired fixtures to attribute a change, but project-wide comparisons with
temporal producers remain inconclusive.

## 5. Review verifier changes

When `siv govern` is available, compare against the protected Git revision.
Use `siv govern evaluate --against origin/main --format json` with Z3.
The protected comparison uses the exact revision and always checks consistency. Exit 0 means a report was produced. Report `validation_exit_code`,
governance status, affected rules, operations and full request IDs separately.
Copy the entire `GOV-` ID (64 hex digits) for explicit approvals.
Only CI authorization checks live votes. Never cast a vote for the reviewer
or weaken policy to clear a finding. Flag unavailable evidence explicitly.
