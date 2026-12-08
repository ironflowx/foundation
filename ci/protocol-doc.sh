#!/usr/bin/env bash
# Usage: ci/protocol-doc.sh [dir]
# docs/protocol.md's obligations ("What to do with each answer", #obligations) have a row for each
# answer an executor can get and each refusal reason of kind Conflict or Unavailable (#399). The
# answers come from the descriptor set ironflowx-proto exports, as OPR-9's check reads it: each
# variant of a real oneof of an ExecutionService method's response, or, for a response without one,
# each of its fields, a repeated message field standing for its message's answers (`Heartbeat`
# item). A row covers an answer when its Call's first backticked name is the method and its
# Answer's first backticked name is the answer. The reasons come from the table under "Refusal
# reasons" in docs/architecture.md, a row of that kind being one whose Rule names `Conflict` or
# `Unavailable`; a row covers one when its Answer's first backticked name is the kind and another is
# the reason. An execution call's Conflict carries no reason (D106), so it asks for no row here.
# With a dir, reads <dir>/protocol.md and <dir>/architecture.md: a fixture.
# Exits 0 when every row is there, 1 naming each one missing, 2 when it cannot read the docs.
set -euo pipefail
cd "$(dirname "$0")/.."
dir=${1:-docs}
code=0
cargo run --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml -- \
  --protocol-doc "$dir/protocol.md" "$dir/architecture.md" || code=$?
# A build that fails (Cargo's 101) could not check.
[ "$code" -le 2 ] || code=2
exit "$code"
