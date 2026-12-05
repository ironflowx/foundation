#!/usr/bin/env bash
# Usage: ci/proto-fields.sh [--write] [proto root...]
# TMR-11: every field of every message of the published proto set is listed, as it is, in the
# committed ci/descriptor-check/fields.txt (or the file PROTO_FIELDS names), and every field of
# v0.5.0's is there as it was: its message, number, name, label, type, JSON name, oneof and proto3
# `optional`. A published client decodes by number, so a field renumbered, retyped or removed
# breaks it unseen; OPR-9's check (ci/execution-descriptor.sh) covers only what ExecutionService
# reaches. A field added, or a 0.6 field changed, fails until the file is updated in the same
# change, so it is always a visible diff; a field of v0.5.0 changed or removed fails either way.
# With no root it checks the set ironflowx-proto exports (wire::FILE_DESCRIPTOR_SET); with roots,
# every .proto file under them, each root searched in order (a fixture). --write writes the file
# from the same set instead. Fetches the tag when the clone lacks it, as CI's does.
# Exits 0 when they match, 1 when they differ, 2 when it cannot compare.
set -euo pipefail
cd "$(dirname "$0")/.."
committed=${PROTO_FIELDS:-ci/descriptor-check/fields.txt}
manifest=ci/descriptor-check/Cargo.toml
write=
if [ "${1:-}" = --write ]; then
  write=1
  shift
fi
roots=("$@")
[ ${#roots[@]} -gt 0 ] || roots=(--exported)
if [ -n "$write" ]; then
  exec cargo run --quiet --locked --manifest-path "$manifest" -- \
    --write-fields "$committed" "${roots[@]}"
fi
tag=v0.5.0
if ! git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null; then
  git fetch -q --depth=1 origin "refs/tags/$tag:refs/tags/$tag" || {
    echo "proto-fields: cannot fetch the tag $tag" >&2
    exit 2
  }
fi
reference=$(mktemp -d)
trap 'rm -rf "$reference"' EXIT
git archive "$tag" crates/ironflowx-proto/proto | tar -x -C "$reference" || {
  echo "proto-fields: cannot read the proto at $tag" >&2
  exit 2
}
code=0
cargo run --quiet --locked --manifest-path "$manifest" -- \
  --fields "$reference/crates/ironflowx-proto/proto" "$committed" "${roots[@]}" || code=$?
# A build that fails (Cargo's 101) could not compare.
[ "$code" -le 2 ] || code=2
exit "$code"
