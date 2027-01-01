---
name: discover-rules
description: >-
  Explore a repository to identify SIV rules worth enforcing. Use when
  onboarding a project or looking for gaps in existing rules. Prioritize
  documented architecture decisions and recurring patterns, then coordinate
  create-rule, create-extractor and apply-rule to implement selected checks.
---

# Discover one to three useful rules

## 1. Find the decisions

Read the README, current architecture decisions, tests and CI. Inspect
existing SIV rules, targets, exceptions and the protected governance policy.
Trace a real operation across two features where possible. Look for
counterexamples and note unexamined or generated code.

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

Use the [field survey](../../examples/field/survey/README.md) for examples
of how to test a convention. For instance, one workspace intentionally
exempts its samples from a lint policy. Compare the selected subjects
with the owner's actual scope before proposing a rule. If a past fix
motivates a check, [replay both revisions](../../examples/field/survey/history.md)
with the same policy. Confirm which subjects changed.

For a [production setup](../../examples/field/production/README.md), trace
one control from its inputs to a review decision. Identify the required
subjects, the comparison revision and which command actually blocks.
Try the same bad change staged and in a clean checkout, leaving a repair
unstaged. Compare finding locations, exceptions and known debt. Measure
a repeat and a representative edit separately before recommending a hook.

## 3. Coordinate the three skills

Group decisions by the facts they need. Inventory existing rules, indexes,
extractors and bindings once. Two import policies can share one dependency
graph. Check whether a new binding alone supplies the missing view.
In read-only mode, give draft logic, file paths and test cases inline.
Skip commands, edits and activation.

1. **[create-rule](../create-rule/SKILL.md)** — When no rule fits, turn the
   spec and allowed/forbidden examples into a tested ruleset package.
   Take its rule ID, parameters and required facts to the next step.
2. **[create-extractor](../create-extractor/SKILL.md)** — Compare those
   requirements with actual raw facts. Reuse an extractor that covers
   them. Create or extend one only for missing evidence and test it on
   source fixtures. If the facts already exist, check the binder first.
3. **[apply-rule](../apply-rule/SKILL.md)** — Connect the package and
   extractor, bind raw facts to the model and activate the rule. Verify
   it alone and with the existing set. See the [worked example](references/controller-imports.md).

Preserve application code, CI, baselines and exceptions. Get approval
before installs or new trust. Report any missing skill or untested step.

## 4. Check who can approve

Check `siv govern --help` before using governance. Release 0.1.1 lacks it.
On a supported build, `siv init` creates `siv/governance.siv`. Preserve
existing policy. Bootstrap needs one explicit repository writer vote and
allows eligible authors to vote. Flag shared agent accounts when independent
review matters. The base policy governs its own changes. Never submit a
vote for a human.

Default `protection behavioral` can miss a weakening outside observed
inputs and L2 cases. For review of every relevant structural change, suggest
`protection strict`. For independent review, use separate identities and
`allow_self_approval false`. Native code can forge the unsigned report even
under strict protection. Review [code ownership and CI status provenance](../../docs/reference/cli.md#before-requiring-the-status)
before requiring the check.

Show what changed, how to run it and what actually passed or failed.
Separate active rules from drafts. Include finding locations, coverage
gaps and the next decision for the team. Offer one or two practical tips
grounded in this repo. For each, name the observation, the change it
suggests and how to check the benefit.
