#!/usr/bin/env bash
# Usage: ci/descriptor-check.sh <argument...>
# Runs ci/descriptor-check with the arguments given, for the checks over it
# (execution-descriptor.sh, proto-fields.sh, protocol-doc.sh). Exits with its code, 0, 1 or 2;
# a build that fails (Cargo's 101) could not check, so exits 2.
set -euo pipefail
cd "$(dirname "$0")/.."
code=0
cargo run --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml -- "$@" || code=$?
[ "$code" -le 2 ] || code=2
exit "$code"
