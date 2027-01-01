# Which guide belongs in this change?

The gallery adds an `uppercase` option to [photo captions](extractor/l2/fixtures/revision/input/current/prints/api.py).
The patch updates the album guide and changes the spacing in the print guide.
A check for *any* documentation edit would accept it. The [guide rule](policy/rules.siv)
checks that the sibling guide changed after normalizing whitespace.

The second rule compares inline `# type: ignore` counts file by file. Removing
one in prints cannot pay for adding one in albums. After a fix lands, the
next comparison uses the smaller count.

## Try it

Use [this checkout’s CLI](../../README.md#select-the-source-cli), Python 3.12,
Git and Z3. Review the [extractor](extractor/extract.py) before running it.
From the SIV repository root, run either command.

```sh
python3 examples/field/production/changes/run.py
siv --project examples/field/production/changes test --integration
```

The [driver](run.py) certifies both packages and runs the integration cases
before creating a temporary Git history. Exit 0 includes these expected failures.

| Edit | What SIV reports |
|---|---|
| Unchanged source | Both modules meet their budgets. Zero interfaces changed. |
| New keyword, wrong guide | `changes.guide` fails on `features/prints/api.py:1`. |
| Fix the guide without staging it | The working tree passes. The staged version still fails. |
| Keep one ignore, then add another | One passes. Two fail `changes.ignores` with and without the cache. |
| Merge a fix that removes the ignore | Adding one back now fails, even with the same interface. |

The second command runs only the [paired fixtures](siv/integration/) and
needs no Git history. They cover a new API, a misleading directory name
and a transfer between files. The [policy guide](policy/contract.md) explains
what the evidence establishes and what still needs review.
