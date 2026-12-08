#!/usr/bin/env bash
# Usage: ci/protocol-doc.sh [dir]
# docs/protocol.md's obligations ("What to do with each answer", #obligations) have a row for each
# answer an executor can get and each refusal reason of kind `Conflict` or `Unavailable` (#399;
# REASONED_KINDS in ci/descriptor-check/src/protocol_doc.rs). The answers come from the descriptor
# set ironflowx-proto exports, as OPR-9's check reads it: each variant of a real oneof of an
# ExecutionService method's response, or, for a response without one, each of its fields, a
# repeated message field standing for its message's answers, as items. A row covers an answer when
# its Call, its anchor aside, is exactly the method backticked (with " item" for an item's) and its
# Answer starts with the answer's name backticked: a row for a case of a call (`BeginStep` with a
# sleep) or for an answer's absence (No `claim`) does not. The reasons come from every table under
# "### Refusal reasons" in docs/architecture.md, before the next heading: each reason a row names,
# under each kind its Rule names as a word, in any case. A row covers one when its Answer names the
# kind and the reason, backticked, and nothing else. An execution call's Conflict carries no reason
# (D106), so it asks for no row here. A reason's row's Call is not compared with the reasons table's
# Operation. The docs are read as they render: HTML comments and fenced code blocks are left out,
# and a table GitHub would read otherwise than this check (a row without its closing `|`, a table
# without outer pipes, a line right after a table) is refused.
# With a dir, reads <dir>/protocol.md and <dir>/architecture.md: a fixture.
# Exits 0 when every row is there, 1 naming each one missing, 2 when it cannot check: a doc it
# cannot read or parse, a set with no ExecutionService, or a build that fails.
set -euo pipefail
cd "$(dirname "$0")/.."
dir=${1:-docs}
code=0
cargo run --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml -- \
  --protocol-doc "$dir/protocol.md" "$dir/architecture.md" || code=$?
# A build that fails (Cargo's 101) could not check.
[ "$code" -le 2 ] || code=2
exit "$code"
