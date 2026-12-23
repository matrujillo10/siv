# Synthetic SDK fixtures

The five files in [`sample/`](sample/) supply source locations and rule metadata for
the synthetic adapter records. Tool names and version fields are test inputs.

## Regenerate

Run `python3 -m unittest discover -s sdk/python -p test_siv_fixtures.py` from the
repository root. `TestFixtureRegeneration` runs `regenerate.sh` in a temporary
copy with local stand-ins that replay the records. The Ruff SHA-256 in
`project_ruff.py` includes the three synthetic messages. Running the harness
with installed tools will not reproduce them.

Before replacement, the harness checks the exact ten output names, the Ruff
projection, both no-match formats and the SDK ast-grep tests. The same
[corpus checks](validate_samples.py) run on stored and staged records.
They pin the five source and rule files in both the sample and the working
copy, including the file list. Keep these trees stable throughout the run.
Review changed inputs, ranges and expectations together before updating pins.

Each positive ast-grep query needs one record. Original relative paths must
identify the intended file in both roots and normalize to the expected SDK
spelling. The stored examples require full line text, UTF-8 byte offsets and
all nested ranges even where the public reader accepts missing data.
Normalized JSON hashes retain rule and metavariable details. The Semgrep pair
must agree on the single call in app/users.py, including its end and native
byte offsets. Only top-level JSON timing is removed from native Semgrep data.
No tool execution or taint propagation is proven by replay.

Use a single writer. Regular files with one link are required. Replacement
is atomic per file on the destination filesystem. Rollback on ordinary
replacement errors is best effort. Readers can see mixed generations.
Interruption or a second failure can leave partial changes, and rollback
can overwrite concurrent writes.

The source projects publish their own notices.

- https://github.com/astral-sh/ruff/blob/main/LICENSE
- https://github.com/ast-grep/ast-grep/blob/main/LICENSE
- https://semgrep.dev/docs/licensing

## Files and exact commands (run inside the copied `sample/`)

| File | Command |
|---|---|
| `astgrep-run-python.stream.jsonl` | `ast-grep run --pattern 'httpx.AsyncClient($$$ARGS)' --lang python --json=stream app` |
| `astgrep-run-python-multiarg.compact.json` | `ast-grep run --pattern 'requests.post($$$ARGS)' --lang python --json=compact app` |
| `astgrep-run-python-metavars.pretty.json` | `ast-grep run --pattern 'requests.get($URL, $$$REST)' --lang python --json=pretty app` |
| `astgrep-run-typescript.stream.jsonl` | `ast-grep run --pattern 'fetch($URL, $$$REST)' --lang ts --json=stream web` |
| `astgrep-scan-rule.stream.jsonl` | `ast-grep scan --rule rules/fetch-without-timeout.yml --json=stream app` |
| `astgrep-run-nomatch.{stream.jsonl,compact.json}` | `ast-grep run --pattern 'nothing_matches_this($$$A)' --lang python --json={stream,compact} app` |
| `ruff.sarif` | `ruff check --isolated --no-cache --select F,B,E --output-format sarif app web` followed by project_ruff.py |
| `semgrep.sarif` | `semgrep scan --config rules/pii-taint.yml --metrics=off --disable-version-check --quiet --no-git-ignore --dataflow-traces --sarif app` |
| `semgrep.json` | same flags with `--json` instead of `--sarif` (then `time` removed) |

The commands above describe the harness interface. The tests use a zero-byte
stream and an empty compact array for no matches. The Python sample places
multibyte characters before a semicolon and a call on the same line.
The Semgrep pair represents a single finding without a flow trace.
