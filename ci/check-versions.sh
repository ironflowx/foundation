#!/usr/bin/env bash
# Usage: ci/check-versions.sh <root>
# Fails unless every published crate of the workspace at <root> is at the workspace version (its
# `[workspace.package]` version), every requirement on a workspace crate names exactly that
# version (`x.y.z`, `^x.y.z` or `=x.y.z`): each entry of `[workspace.dependencies]`, used or not,
# and each dependency of the workspace's packages and of every package under <root>/examples; and
# the newest release section of <root>/CHANGELOG.md (its first `## <digit>` heading) is that
# version. Skipped, as naming no version on purpose: a path-only requirement (`*`) of a
# dev-dependency, which Cargo strips when it packages, or of an unpublished package; and a git
# requirement of a dev-dependency (the behaviors' v0.5.0 client, TMR-9).
# shortcut: a path dependency written with `version = "*"` reads as path-only, since Cargo reports
# both as `*`; no manifest here writes one. Upgrade to a TOML reader if one ever does.
# A `[workspace.dependencies.<name>]` table, or a member's entry it cannot read, is refused.
# Needs `jq`.
set -euo pipefail
root=$1
# The lines of one table of a TOML file, header excluded.
table() { awk -v t="[$2]" '/^\[/ { on = ($0 == t); next } on' "$1"; }
version=$(table "$root/Cargo.toml" workspace.package |
  sed -nE "s/^version *= *[\"']([0-9]+\.[0-9]+\.[0-9]+)[\"'] *(#.*)?$/\1/p")
[ "$(grep -c . <<<"$version")" -eq 1 ] ||
  { echo "$root/Cargo.toml: no single [workspace.package] version"; exit 1; }

meta() { cargo metadata --offline --no-deps --format-version 1 --manifest-path "$1"; }
workspace=$(meta "$root/Cargo.toml")
members=$(jq -c '[.packages[].name]' <<<"$workspace")
published=$(jq '[.packages[] | select(.publish != [])] | length' <<<"$workspace")
# Assigned first, so a jq that fails stops the check (set -e) instead of reporting nothing.
found=$(jq -r --arg v "$version" '.packages[] | select(.publish != [] and .version != $v)
  | "\(.manifest_path): \(.name) is at \(.version), not the workspace version \($v)"' <<<"$workspace")

# [workspace.dependencies], used or not: `cargo metadata` shows only what a package inherits.
while IFS= read -r line; do
  [[ $line =~ ^([A-Za-z0-9_-]+)\ *=\ *(.*)$ ]] || continue
  name=${BASH_REMATCH[1]} value=${BASH_REMATCH[2]}
  [[ $value =~ package\ *=\ *\"([^\"]+)\" ]] && name=${BASH_REMATCH[1]}
  jq -e --arg n "$name" 'index($n)' <<<"$members" >/dev/null || continue
  if [[ $value =~ ^\"([^\"]*)\" || $value =~ version\ *=\ *\"([^\"]*)\" ]]; then
    req=${BASH_REMATCH[1]}
    [[ $req == "$version" || $req == "^$version" || $req == "=$version" ]] ||
      found+=$'\n'"$root/Cargo.toml: [workspace.dependencies] requires $name $req, not $version"
  else
    found+=$'\n'"$root/Cargo.toml: [workspace.dependencies] $name names no version it can read"
  fi
done < <(table "$root/Cargo.toml" workspace.dependencies)
# `|| [ $? -eq 1 ]`: no match passes, a grep that fails stops the check.
tables=$(grep -cE '^\[workspace\.dependencies\.' "$root/Cargo.toml" || [ $? -eq 1 ])
if [ "$tables" -ne 0 ]; then
  found+=$'\n'"$root/Cargo.toml: a [workspace.dependencies.<name>] table, which this check cannot read"
fi

# Every package of the workspace and of every manifest under examples/, each once.
manifests=("$root/Cargo.toml")
if [ -d "$root/examples" ]; then
  examples=$(find "$root/examples" -name Cargo.toml -not -path '*/target/*' | sort)
  while IFS= read -r manifest; do [ -z "$manifest" ] || manifests+=("$manifest"); done <<<"$examples"
fi
packages=$(for manifest in "${manifests[@]}"; do meta "$manifest"; done |
  jq -s 'map(.packages[]) | unique_by(.id)')
deps=$(jq -c --argjson m "$members" '[.[] as $p | $p.dependencies[]
  | select(.name as $n | $m | index($n))
  | . + {from: "\($p.manifest_path): \($p.name)", published: ($p.publish != [])}]' <<<"$packages")
found+=$'\n'$(jq -r --arg v "$version" '.[]
  | if (.source // "") | startswith("git+") then
      select(.kind != "dev") | "\(.from) requires \(.name) from git, not \($v)"
    elif .req == "*" and .path != null then
      select(.kind != "dev" and .published) | "\(.from) requires \(.name) by path alone, not \($v)"
    else
      select(.req != "^\($v)" and .req != "=\($v)") | "\(.from) requires \(.name) \(.req), not \($v)"
    end' <<<"$deps")
reqs=$(jq --arg v "$version" 'map(select(.req == "^\($v)" or .req == "=\($v)")) | length' <<<"$deps")

heading=$(grep -m 1 -E '^## [0-9]' "$root/CHANGELOG.md" || [ $? -eq 1 ])
read -r _ released _ <<<"$heading"
[ "${released:-}" = "$version" ] ||
  found+=$'\n'"$root/CHANGELOG.md: newest release section is ${released:-missing}, not $version"

found=$(sed '/^$/d' <<<"$found")
if [ -n "$found" ]; then
  echo "$found"
  exit 1
fi
echo "versions: $published published crates and $reqs requirements at $version"
