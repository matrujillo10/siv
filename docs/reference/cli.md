# CLI reference

Run SIV at the project root or use `siv --project <path>` before a subcommand. Use `siv <command> --help` for its accepted flags.

## 1. Command surface

| Command | Purpose |
|---|---|
| `siv init` | Create the initial project configuration. |
| `siv doctor` | Inspect the local environment and extractor availability. |
| `siv run` | Evaluate configured rules against extracted facts and print a Guarantee Report. Static analysis is the default. |
| `siv run --strict-coverage` | Make zero or unknown coverage and dangling relation endpoints block a successful run. |
| `siv run --no-cache` | Extract facts again. An external index still needs to be regenerated after source changes. |
| `siv facts --stats` | Inspect entity and relation counts. |
| `siv binder --resolved` | Inspect the effective binder. |
| `siv emit-rules --check` | Check whether the generated rule documentation is current. |
| `siv verify --strict` | Check rule consistency with Z3 and treat warnings as blocking. |
| `siv run --l1` | Include the composed consistency analysis in the run report. |
| `siv test-l2` | Run certification checks for a rule or extractor package. |

Use the [baseline commands](baselines.md) to track known violations separately from new ones.

## 2. Output formats (`--format`)

- `human` is the default. Each finding includes a rule name, a reason and the source location when available.
- `json` provides structured results for automation. Inspect coverage and blind spots alongside verdicts.
- `sarif` exports SARIF 2.1.0 from `siv run`. Add `--include-baselined` to include known violations as suppressed results.

## 3. Semantic exit codes

| Exit | Meaning | Next step |
|---|---|---|
| 0 | No blocking failure | Check coverage and any baselined findings. |
| 1 | Violation, stale baseline or consistency conflict | Inspect the reported rule and affected entities. |
| 2 | Missing evidence, unclassified entities under a blocking policy or invalid command usage | Read the diagnostic and check inputs and arguments. |
| 3 | Technical error | Inspect syntax, extractor failures, timeouts and solver availability. |

## Verdicts and coverage

A rule may pass, fail, encounter a technical error, lack evidence or be skipped. A report can contain several verdicts and has one process exit code. For example, a misspelled layer can match no modules. With strict coverage, SIV reports `NO_EVIDENCE` for that check. Inspect the indexed names before accepting any result.

## Verifier governance

Use a source build that includes `siv govern`. The packaged 0.1.1 CLI predates governance. Before comparing revisions, update the [extractor manifests](extractor-contract.md) on both sides.

`siv init` creates the project policy in `siv/governance.siv`. In a Git checkout, run `siv govern --against origin/main` to see which changes require approval. Both verifiers inspect the same candidate code. Use `siv run --govern` to include this check in local validation. Ordinary `siv run` skips governance.

For CI, `siv init --ci github` installs two optional workflow templates. Configure and test them before requiring the status. Keep approval credentials in the authorization workflow.

- `siv govern evaluate --report governance-report.json` writes the comparison. Exit 0 means the report was produced, even if approval is pending or the result is inconclusive.
- `siv govern authorize governance-report.json` checks the live PR and its approvals. In the default enforcement mode, only `PASSED` exits 0. Pending or denied requests exit 1, incomplete evidence exits 2 and technical errors exit 3.

Both commands support human, JSON and Markdown output. Use `--report` for a JSON file independent of the console format.
