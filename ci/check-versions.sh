#!/usr/bin/env bash
# Usage: ci/check-versions.sh <root>
# Fails unless every published crate of the workspace at <root> is at the workspace version, every
# requirement on a workspace crate, in the workspace or in <root>/examples/*, names exactly that
# version (`^x.y.z`), and the newest release section of <root>/CHANGELOG.md is that version.
# A path-only requirement (`*`) names none: Cargo strips it from a dev-dependency when it
# packages, a self dev-dependency here, and refuses it elsewhere. A git one (the behaviors' v0.5.0
# client) is another release on purpose. Both are skipped.
# Needs `jq`.
set -euo pipefail
root=$1
version=$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' "$root/Cargo.toml" | head -n 1)
[ -n "$version" ] || { echo "$root/Cargo.toml: no workspace version"; exit 1; }

meta() { cargo metadata --offline --no-deps --format-version 1 --manifest-path "$1"; }
workspace=$(meta "$root/Cargo.toml")
members=$(jq -c '[.packages[].name]' <<<"$workspace")
published=$(jq '[.packages[] | select(.publish != [])] | length' <<<"$workspace")
# Assigned first, so a jq that fails stops the check (set -e) instead of reporting nothing.
found=$(jq -r --arg v "$version" '.packages[] | select(.publish != [] and .version != $v)
  | "\(.manifest_path): \(.name) is at \(.version), not the workspace version \($v)"' <<<"$workspace")

reqs=0
for manifest in "$root/Cargo.toml" "$root"/examples/*/Cargo.toml; do
  [ -f "$manifest" ] || continue
  data=$(meta "$manifest")
  # Requirements on a workspace crate, but git ones.
  internal=$(jq -c --argjson m "$members" '[.packages[] as $p | $p.dependencies[]
    | select(.name as $n | $m | index($n)) | select((.source // "") | startswith("git+") | not)
    | . + {from: "\($p.manifest_path): \($p.name)"}]' <<<"$data")
  found+=$'\n'$(jq -r --arg v "^$version" '.[] | select(.req != $v and (.req != "*" or .path == null))
    | "\(.from) requires \(.name) \(.req), not \($v)"' <<<"$internal")
  reqs=$((reqs + $(jq --arg v "^$version" 'map(select(.req == $v)) | length' <<<"$internal")))
done

released=$(sed -nE 's/^## ([0-9]+\.[0-9]+\.[0-9]+) .*/\1/p' "$root/CHANGELOG.md" | head -n 1)
[ "$released" = "$version" ] ||
  found+=$'\n'"$root/CHANGELOG.md: newest release section is ${released:-missing}, not $version"

found=$(grep . <<<"$found" || true)
if [ -n "$found" ]; then
  echo "$found"
  exit 1
fi
echo "versions: $published published crates and $reqs requirements at $version"
