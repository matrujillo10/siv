# Did we fix the query or change the rule?

The [users service](../python-layers/app/users/service.py) runs SQL on line 5.
The [rule](../python-layers/policy/rules/queries_in_db.siv) reserves SQL for
the database layer. Four edits clear that finding. Only one fixes the service.

## Try all four edits

Use Git 2.23+, Python 3.10+ and a source build that includes `siv govern`.
Review the [extractor](../python-layers/extractor/extract.py) and
[script](compare.py) first. Run from the SIV checkout root.

```sh
cargo build --locked -p siv-cli
python3 examples/governance/compare.py ./target/debug/siv
```

The script copies the Python layers project into a temporary Git repository,
commits the original rule and [policy](governance.siv), then compares each edit
against that commit. It checks the results and removes the temporary repository
on exit. No remote, GitHub credentials or approval comments are needed.

| Change | Application exit | Governance evaluation | Request |
| --- | --- | --- | --- |
| Unchanged service | 1 | PASSED | None |
| Call `find_user()` | 0 | PASSED | None |
| Allow SQL in services | 0 | PENDING_APPROVAL | `verifier_weakening` |
| [Exempt service queries](exceptions.siv) | 0 | PENDING_APPROVAL | `exceptions` |
| Freeze the finding | 0 | PENDING_APPROVAL | `baselines` |

Both verifiers inspect the **same candidate code**. When the service calls
`find_user()`, both see the fix. When the rule changes, only the proposed rule
accepts the original query. The exception covers matching service queries,
whereas the baseline records the identity of the current finding.

## Read a PR report

The script uses `siv govern evaluate --against HEAD --strict-coverage --format json`.
Exit 0 means a report was produced. Check `validation_exit_code` even when
`status` is `PASSED`. The first row still blocks authorization.

The example policy asks a repository writer other than the PR author to
review each request. For a real PR, use the full ID from that PR's CI report
after `/siv approve` on the first line of a comment. The separate authorization
job checks the vote. Approval cannot waive a validation failure.

Read the [CI requirements](../../docs/reference/cli.md#before-requiring-the-status)
before enabling the status. The local demo does not exercise the GitHub provider.
