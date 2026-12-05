#!/usr/bin/env bash
# Usage: ci/execution-descriptor.sh [proto root...]
# With no root it checks the descriptor set ironflowx-proto exports (wire::FILE_DESCRIPTOR_SET),
# what executors are served; with roots, a fixture.
# OPR-9: ExecutionService's descriptor is byte for byte foundation's at v0.5.0, but for the
# additions the 0.6 PRD's "Amends" table lists. Compiles ironflowx/v1/execution.proto from the roots
# given, searched in order, and from the v0.5.0 tag's, and compares the file's descriptor and every
# type of another file it reaches, with the files those are in and the custom options' definitions,
# without source info: comments may change, nothing an executor sends or reads may. The additions,
# each pinned as it is encoded, are listed in ci/descriptor-check/src/main.rs (`ADDED`, `NEW`).
# Fetches the tag when the clone lacks it, as CI's does.
# Exits 0 when they match, 1 when they differ, 2 when it cannot compare.
set -euo pipefail
cd "$(dirname "$0")/.."
roots=("$@")
[ ${#roots[@]} -gt 0 ] || roots=(--exported)
tag=v0.5.0
if ! git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null; then
  git fetch -q --depth=1 origin "refs/tags/$tag:refs/tags/$tag" || {
    echo "execution-descriptor: cannot fetch the tag $tag" >&2
    exit 2
  }
fi
reference=$(mktemp -d)
trap 'rm -rf "$reference"' EXIT
git archive "$tag" crates/ironflowx-proto/proto | tar -x -C "$reference" || {
  echo "execution-descriptor: cannot read the proto at $tag" >&2
  exit 2
}
code=0
cargo run --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml -- \
  "$reference/crates/ironflowx-proto/proto" "${roots[@]}" || code=$?
# A build that fails (Cargo's 101) could not compare.
[ "$code" -le 2 ] || code=2
exit "$code"
