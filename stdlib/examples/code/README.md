# Example: `siv-stdlib-code` over a layered Python service

A small, realistic consumer project: `services/orderdesk` is a hexagonal Python service (`domain`, `adapters`,
`api`) with a SCIP index (`services/orderdesk/index.scip`) derived from scip-python 0.6.8 output.
The projection removes external symbol documentation, including signature help. Symbol identifiers
such as those labeled `python-stdlib 3.11` remain. The example is checked by the starter rules of
[`stdlib/rulesets/code`](../../rulesets/code/README.md).

```text
services/orderdesk/orderdesk/
  domain/    models.py ports.py pricing.py discounts.py services.py legacy_bridge.py
  adapters/  sql_repo.py http_notifier.py
  api/       handlers.py
siv/   deps.toml runtime.toml ruleset.siv binder.siv exceptions.siv
```

## Run it

From the SIV repository root, review the [SCIP companion](../../scip/README.md)
and build it beside `siv`. Use a disposable checkout to try baseline changes.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-scip
export PATH="$PWD/target/debug:$PATH"
cd stdlib/examples/code
siv run --static --no-cache                 # exit 1: five rules fail
siv baseline freeze && siv run --static     # exit 0: every finding BASELINED
siv run --format sarif > siv.sarif          # code-scanning annotations
```

`siv/runtime.toml` sets `trusted = true` for the extractor because it lives outside the project root (ADR-012).

## The intentional violations

| rule (as configured in `siv/ruleset.siv`) | finding | where |
|---|---|---|
| `arch.layer_isolation` (`orderdesk.domain` must not import `orderdesk.adapters`/`orderdesk.api`) | `domain.services` imports `adapters.sql_repo` | `domain/services.py` |
| `arch.layer_calls` (same layers) | `default_service` references `adapters.sql_repo.make_repository` | `domain/services.py:22` |
| `arch.no_import_cycles` | `domain.pricing` <-> `domain.discounts` (one finding per module) | `domain/pricing.py`, `domain/discounts.py` |
| `arch.forbidden_external_imports` (`orderdesk.domain` must not import `requests`, `SQLAlchemy`, `boto3`) | `domain.services` imports `requests` | `domain/services.py` |
| `arch.ports_have_implementations` (`orderdesk.domain.ports`) | `AuditLog` has no implementation | `domain/ports.py:20` |

`domain/legacy_bridge.py` imports and uses the SQL adapter on purpose. It would add one more `layer_isolation`
and one more `layer_calls` finding, and is **excepted** in [`siv/exceptions.siv`](siv/exceptions.siv) with a
reason. An exception names a binding, so [`siv/binder.siv`](siv/binder.siv) declares one binding per excepted
entity next to the preset import.

Adapters importing `requests` and `SQLAlchemy`, and `api` importing everything, are allowed: the rules only constrain
the domain.

## Regenerating the index

[`regenerate-index.sh`](regenerate-index.sh) creates `/tmp/siv-code-example-index` and stops if it already
exists. It copies the service there and runs
`scip-python index . --project-name orderdesk --project-version 0.1.0 --output index.scip`.
The fixed path stabilizes `project_root` alone. The documented environment uses scip-python 0.6.8,
Python 3.13 and `pip install -r services/orderdesk/requirements.txt` (requests 2.34.2, SQLAlchemy
2.1.10). The indexer resolves imports against the installed packages.

[`fixture_indexes.py`](../../scip/fixture_indexes.py) checks the source and capture hashes, strips
external documentation from recognized captures and verifies the projected bytes before replacement.
Use Python 3.10+ and an exclusive checkout. Changed sources or unknown captures require fresh review.
The host cannot detect stale indexes. See [fixture regeneration](../../scip/README.md#real-fixtures-and-certification).
