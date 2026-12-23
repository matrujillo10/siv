#!/usr/bin/env bash
# Regenerates services/orderdesk/index.scip from a pinned capture without external documentation. The sources are not touched.
#
# Documented capture environment:
#   npm i -g @sourcegraph/scip-python@0.6.8          (scip-python 0.6.8)
#   python 3.13.18, pip install -r services/orderdesk/requirements.txt   (requests 2.34.2, SQLAlchemy 2.1.10)
#
# The index records its absolute `project_root`, so a fixed path stabilizes that field only.
# This script accepts only the reviewed fixture. In other projects the
# `.scip` must come from the same revision as the sources.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work=/tmp/siv-code-example-index
# Keep the recorded root but never delete a pre-existing directory.
mkdir -m 700 "$work"
trap 'rm -rf -- "$work"' EXIT
cp -r "$here/services/orderdesk" "$work/orderdesk"
rm -f "$work/orderdesk/index.scip"
(cd "$work/orderdesk" &&
  scip-python index . --project-name orderdesk --project-version 0.1.0 --output index.scip)
python3 -IB "$here/../../scip/fixture_indexes.py" example "$work" "$here/services"
