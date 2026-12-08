#!/usr/bin/env bash
# Usage: ci/protocol-doc.sh [dir]
# docs/protocol.md's obligations ("What to do with each answer", #obligations) have a row for each
# answer an executor can get, read from the descriptor set ironflowx-proto exports, as OPR-9's
# check reads it, and for each refusal reason of kind `Conflict` or `Unavailable` in
# docs/architecture.md's "Refusal reasons", and for each of those kinds without a reason (#399).
# The rules, what counts as a row and what the check does not see are written out once, in
# ci/descriptor-check/src/protocol_doc.rs.
# With a dir, reads <dir>/protocol.md and <dir>/architecture.md: a fixture.
# Exits 0 when every row is there, 1 naming each one missing, 2 when it cannot check: a doc it
# cannot read or parse, a set with no ExecutionService, or a build that fails.
set -euo pipefail
cd "$(dirname "$0")/.."
dir=${1:-docs}
ci/descriptor-check.sh --protocol-doc "$dir/protocol.md" "$dir/architecture.md"
