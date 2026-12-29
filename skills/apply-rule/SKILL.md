---
name: apply-rule
description: >-
  Apply or debug a specific SIV rule. Trace findings through code and facts
  to identify real violations, false positives and missed cases.
---

# Apply a SIV rule

## 1. Define the violation

Read the policy, tests, exceptions and current invariant. State what is
forbidden, where and for how long. Cite the source. If the implementation
checks something else, explain the difference before changing the contract.

## 2. Prove or disprove the assumption

Treat syntax as a lead. Trace each finding back to its origin and forward
to its effect. Record the `file:line` chain. Follow the same value or object
through aliases, wrappers, branches and cleanup, including errors. Look for
a safe case with the same syntax and a violation with different syntax.

**Example — `no-process-state`.** If request data must not survive a call,
trace the request to a write and check what still references it after return.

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

## 3. Encode the evidence

For read-only reviews, stop at a proposed change and test cases. Otherwise,
run `siv --project <root> doctor --format json`. Initialize only if needed.
Review commands and obtain approval before installing tools or extending trust.

- **Extract** facts with stable identities and locations. Check existing
  output first. Use syntax for declarations, resolved symbols for targets
  and dataflow for value origin and lifetime. For new or changed extractors,
  follow `create-extractor` and run `siv test-l2 <package>`.
- **Map** those facts in `siv/binder.siv`. Preserve which source, write
  and storage object belong together.
- **Evaluate** the policy in SIV. Update only the required dependencies,
  targets and enabled rules. Preserve exceptions, baselines and CI.

## 4. Verify and report

```bash
siv --project <root> verify --strict
siv --project <root> run --static --strict-coverage
siv --project <root> facts --stats
siv --project <root> binder --resolved
```

Test a direct violation, an indirect one, a similar safe case and an
unresolved path in isolated fixtures. Check the expected rule and line,
actual bound inputs and visible coverage gaps. After extractor changes,
compare cached and `--no-cache` results, including a helper-only edit.

Quote the original SIV verdict separately from your conclusion. Report
confirmed violations, false positives, unresolved paths and skipped checks.
A missing fact cannot establish safety.

## 5. Review verifier changes

When `siv govern` is available, compare against the protected Git revision.
Use the checks required by CI in the same run, for example
`siv govern evaluate --against origin/main --strict-coverage --l1 --format json`
with Z3. Exit 0 means a report was produced. Report `validation_exit_code`,
governance status and affected rules, operations and request IDs separately.
Only CI authorization checks live votes. Never cast a vote for the reviewer
or weaken policy to clear a finding. Flag unavailable evidence explicitly.
