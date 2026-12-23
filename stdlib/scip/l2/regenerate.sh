#!/usr/bin/env bash
# Regenerates the committed SCIP indexes of l2/fixtures/{small,medium,large} with the real
# indexers, removing Python external symbol documentation before checking expected facts with `siv-extract-scip`. The sources are committed and are
# not touched; only `index.scip` and `expected.facts.jsonl` change.
#
# Documented indexer versions:
#   npm i -g @sourcegraph/scip-python@0.6.8 @sourcegraph/scip-typescript@0.6.2
#   go install github.com/scip-code/scip-go/cmd/scip-go@v0.2.10
#
# Indexing happens under a fixed path (/tmp/siv-scip-fixtures/...) because an index records
# its absolute `project_root`; a fixed path stabilizes that field only.
#
# Usage: stdlib/scip/l2/regenerate.sh [path/to/siv-extract-scip]   (default: from PATH)
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
extractor="${1:-siv-extract-scip}"
work=/tmp/siv-scip-fixtures
# Keep the recorded root but never delete a pre-existing directory.
mkdir -m 700 "$work"
trap 'rm -rf -- "$work"' EXIT
for size in small medium large; do
  mkdir -p "$work/$size"
  cp -r "$here/fixtures/$size/input" "$work/$size/input"
  find "$work/$size/input" -name index.scip -delete
done

# small: Python (scip-python), project root = the fixture input directory.
(cd "$work/small/input" &&
  scip-python index . --project-name shop --project-version 1.0.0 --output index.scip)

# medium: TypeScript (scip-typescript); `npm ci` installs the locked @types/node.
(cd "$work/medium/input" && npm ci --no-audit --no-fund && scip-typescript index --output index.scip && rm -rf node_modules)

# large: one index per service, three languages in one scope.
(cd "$work/large/input/billing-py" &&
  scip-python index . --project-name billing --project-version 0.3.0 --output index.scip)
(cd "$work/large/input/gateway-ts" && npm ci --no-audit --no-fund && scip-typescript index --output index.scip && rm -rf node_modules)
(cd "$work/large/input/ledger-go" && scip-go --output index.scip)

python3 -IB "$here/../fixture_indexes.py" l2 "$work" "$here/fixtures" "$extractor"
