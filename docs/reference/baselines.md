# Baseline reference

A baseline records known violations that a project accepts temporarily. A new violation still blocks the check.

## Author permission

Rules block new and existing violations by default. The author can put `allow baseline` next to `summary` in the body of a rule, prohibition or opaque rule. The rule `arch.queries_in_db` in `examples/python-layers` and the standard library rules used in the adoption guides opt in. No project setting grants this permission. Governance still controls approval of particular baseline changes.

Bulk `freeze` and `prune` select eligible rules. Targeting an ineligible rule explicitly exits with code `3`, even when it has no findings. Neither `--allow-grow` nor `--allow-stale` can grant permission.

**Upgrade.** Review each committed baseline with its rule author. If the declaration lacks `allow baseline`, verification rejects the file before extraction. Remove that file explicitly and address the findings, or upgrade to an author-approved rule that permits baselining. A format-only `baseline migrate` never grants permission. A file for a removed rule still produces an orphan warning and prevents automatic pruning.

### Frozen measurements

A rule author can restrict how much existing debt a baseline may cover. Consider a rule that checks `f.complexity <= 10` for each function. Give it this permission inside the rule body.

```text
allow baseline when f.complexity <= baseline.f.complexity
```

Only one required `Int` field on a top-level subject can be compared, and the field on each side must match. For a function with complexity 15, `siv baseline freeze` records `"field": "0.complexity"` under the file's top-level `frozen` key and stores 15 in `frozen.values` under the entry fingerprint. Each entry must have exactly one recorded integer. A `frozen` annotation inside an entry is ordinary user metadata. The number is the zero-based position in the top-level `for` tuple. Renaming `f` keeps the grant intact. Moving the measurement to another tuple member requires a new grant. Diagnostics show the current name, for example `item.complexity`. Changes to a measurement never change a finding’s identity.

| Complexity now | Result for that same function |
| --- | --- |
| 16 | `FAIL`. The CLI reports both values. |
| 15 or 12 | `BASELINED`. The stored ceiling stays at 15. |
| 10 | The rule passes. The old entry is stale and can be pruned after conclusive evaluation. |

The ceiling compares against the original snapshot. An improvement from 15 to 12 followed by a rise to 13 can still use this permission. To enforce progress between project revisions use a separate revision comparison. A matching exception takes precedence. Removing the exception restores the original ceiling.

The JSON report includes `evidence.baseline` with `field`, `current` and, when recorded, `frozen`. Neither `prune` nor `freeze --allow-grow` rewrites a retained measurement, even after a breach. `--allow-grow` can add new identities only. Replacing the recorded value of the same field fails `baseline check --against <ref>` and the protected comparison. A local run without a reference trusts the committed file. To add, replace or remove a measurement clause, change the rule and explicitly re-freeze its entries together in one change. Remove the old file in a working copy before the freeze. Review the new file against the original, including any new subjects. `baseline check --against` reports retained tuples with a changed measurement contract as `reconfigured` and exits 1. Protected evaluation requests a new baseline grant for each such tuple under the existing policy. A policy that denies new grants still denies the transition. The format migration cannot reconstruct a historical value.

## 1. Stable canonical violation fingerprint

A match depends on the rule name and ordered identifiers of the violating entities. Moving an import down a few lines preserves the match. Renaming a module can change its identifier and produce both a new finding and a stale entry.

## 2. Baseline storage format (`siv/baselines/`)

SIV stores per-rule JSON files under `siv/baselines/`. Review baseline changes alongside the corresponding rule and project changes. The parameter hash is audit metadata. Recheck the scope whenever rule parameters change.

## 3. Precedence against `exceptions`

SIV evaluates the rule first. A matching exception takes precedence over a baseline. The violation appears in `exempted_findings`, and an existing entry stays in the baseline without counting towards `baselined_findings`.

Suppose a baseline records A. Then a predicate covers A and a new violation B. Both `prune` and `freeze --allow-grow` keep A and leave B out. Removing the exception restores A’s baseline coverage and makes B block the run. Fixing A removes its raw violation, so a conclusive run can mark A stale even while the predicate still covers B.

See [exception usage](cli.md#exception-usage) for per-declaration counts and overlap.

## 4. Enforced ratchet semantics & CLI

| Command | Effect |
|---|---|
| `siv baseline freeze` | Record existing findings after review. Growing an existing baseline requires `--allow-grow`. |
| `siv baseline prune` | Drop stale entries without accepting new violations. |
| `siv baseline migrate` | Update the baseline format without evaluating rules. |
| `siv baseline check --against <git-ref>` | Check for additions and changes to frozen measurements against the exact Git revision. |

For example, suppose `HEAD` records a complexity ceiling of 15. Run `siv baseline check --against HEAD` after editing the baseline files.

| Working-tree change | Exit | What to inspect |
| --- | --- | --- |
| Remove a resolved violation or migrate the format alone | `0` | No growth or change to a retained grant. |
| Add a baseline file or a violation | `1` | In JSON, inspect `grown[].new_file` and `grown[].added`. |
| Add, remove or replace the measured field on a retained violation | `1` | `grown[].reconfigured` lists the affected entries even when `added` is empty. |
| Change the recorded 15 to 17 or 12 for the same field and violation | `3` | Restore the original reading. A change to the actual function belongs in the source code. |

Both `freeze` and `prune` require successful L1 consistency. A violation of a consistent rule can be recorded. A solver error or a contradiction leaves every file untouched. Neither `migrate` nor `check` evaluates the rules.

Use `--rule <name>` with freeze, prune or migrate to limit the operation to one rule. Run `siv run` after pruning. By default a stale entry blocks the run. The flag `--allow-stale` changes that behavior for the current run.

## 5. Recovering from a missing evaluation

If the rule is absent, a backend fails without identifying the violation, or evaluation is inconclusive, SIV cannot tell whether a recorded violation was fixed. Both `freeze` and `prune` refuse to change a selected baseline in this state. The command exits with code `3` and leaves every selected file untouched. The same protection applies with `--allow-grow`.

Restore the rule and its inputs, then rerun verification. Use `--rule <name>` to work on an independent rule with a conclusive verdict. When retiring a rule intentionally, remove its file from `siv/baselines/` explicitly and review the deletion with the rule change.

## Upgrading a governed project with existing baselines

A protected branch created before `allow baseline` may still contain a file for a rule with no permission. Only the governance reference reads those files without applying them. The reference retains every raw violation. The saved governance evaluation records ignored files in `diagnostics`, including on a repair that needs no authorization. All files must still parse and validate. An ordinary run and the proposed verifier reject unpermitted files.

A repair change can remove the file and fix the violations. If the rule author instead enables permission and the project retains the old file, the comparison treats those entries as newly accepted debt, subject to the protected branch’s baseline approval policy.
