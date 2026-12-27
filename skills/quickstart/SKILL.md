---
name: quickstart
description: >-
  Onboard a repository to SIV. Discover architecture decisions and recurring
  patterns, then generate the first rules from system boundaries to modules.
  For a named policy or disputed finding, use apply-rule.
---

# Start with one to three useful rules

## 1. Find the decisions

Read the README, current architecture decisions, tests and CI. Inspect
existing SIV rules, targets and exceptions. Trace a real operation across
two features where possible. Look for counterexamples and note unexamined
or generated code.

## 2. Choose the broadest supported rules first

| Scope | Example |
| --- | --- |
| Architecture | Controllers import only their own service among feature modules. |
| Between modules | Users can call Sites’ service but cannot import its private queries. |
| Within a module | Sites normalizes hostnames before saving them. |

Cite the source and scope of each decision. Check deviations from documented
or tested requirements as possible violations. Keep inferred conventions
disabled until confirmed. If requirements conflict or evidence is missing,
explain the gap and move to the next supported check.

## 3. Implement and demonstrate

- Reuse existing rules and extractors. Extend the current project in place.
  Initialize only if needed. For read-only requests, give draft logic,
  target files and test cases inline without running commands or editing.
- Use `apply-rule` for each selection. Provide the decision, source paths,
  required facts, an allowed example and a violation. For new rules, create
  a local policy package, document the repair and wire the bindings.
  See the [worked example](references/controller-imports.md).
- Test each rule alone and with the existing set. Preserve application code,
  CI, baselines and exceptions. Get approval before installs or new trust.

Show what changed, how to run it and what actually passed or failed.
Separate active rules from drafts. Include finding locations, coverage
gaps and the next decision for the team.
