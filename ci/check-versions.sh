#!/usr/bin/env bash
# Usage: ci/check-versions.sh <root>
# Fails unless, for the workspace at <root>:
# - its published crates are exactly those <root>/ci/public-api.sh lists as `published` (so the
#   facade cannot drop out unseen), each at the workspace version, `[workspace.package]`'s, which
#   is also the first `version = "x.y.z"` line of Cargo.toml, as ci/release.sh reads it;
# - every requirement on a workspace crate names exactly that version (`x.y.z`, `^x.y.z` or
#   `=x.y.z`): each `[workspace.dependencies]` entry, used or not, and each dependency of the
#   workspace's packages and of every package under <root>/examples;
# - CHANGELOG.md's first `## <digit>` heading is `## <version> `, the section the release reads.
# Skipped, as naming no version on purpose: a path-only requirement (`*`) of a dev-dependency,
# which Cargo strips when it packages, or of an unpublished package; and a git requirement of a
# dev-dependency (the behaviors' v0.5.0 client, TMR-9).
# shortcut: a path dependency written with `version = "*"` reads as path-only, since Cargo reports
# both as `*`; no manifest here writes one. Upgrade if one ever does.
# Needs `jq`, and Python 3.11 or later for `tomllib`: Cargo reports neither the workspace's own
# version nor an unused `[workspace.dependencies]` entry.
set -euo pipefail
root=$1
python3 -c 'import tomllib' 2>/dev/null ||
  { echo "check-versions: needs python3 3.11 or later (tomllib)"; exit 2; }

# The workspace version and every [workspace.dependencies] entry, as Cargo's TOML reads them.
manifest=$(python3 -c '
import json, sys, tomllib
ws = tomllib.load(open(sys.argv[1], "rb")).get("workspace", {})
deps = []
for key, d in ws.get("dependencies", {}).items():
    d = {"version": d} if isinstance(d, str) else d
    deps.append({"name": d.get("package", key), "req": d.get("version"),
                 "path": "path" in d, "git": "git" in d})
print(json.dumps({"version": ws.get("package", {}).get("version"), "deps": deps}))
' "$root/Cargo.toml")
version=$(jq -r '.version // empty' <<<"$manifest")
[ -n "$version" ] || { echo "$root/Cargo.toml: no [workspace.package] version"; exit 1; }
found=""
released=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
released=${released%%$'\n'*}
[ "$released" = "$version" ] ||
  found+=$'\n'"$root/Cargo.toml: ci/release.sh reads version ${released:-none}, not $version"

meta() { cargo metadata --offline --no-deps --format-version 1 --manifest-path "$1"; }
workspace=$(meta "$root/Cargo.toml")
members=$(jq -c '[.packages[].name]' <<<"$workspace")
found+=$'\n'$(jq -r --arg v "$version" '.packages[] | select(.publish != [] and .version != $v)
  | "\(.manifest_path): \(.name) is at \(.version), not the workspace version \($v)"' <<<"$workspace")

# The published crates against ci/public-api.sh's list, which every crate must be in.
listed=$(awk '/^published=\(/ { on = 1 } on { print } on && /\)/ { exit }' "$root/ci/public-api.sh")
listed=$(tr -s '()= \n' '\n' <<<"${listed#published}" | sed '/^$/d' | sort)
published=$(jq -r '.packages[] | select(.publish != []) | .name' <<<"$workspace" | sort)
only_listed=$(comm -23 <(echo "$listed") <(echo "$published"))
only_published=$(comm -13 <(echo "$listed") <(echo "$published"))
for name in $only_listed; do
  found+=$'\n'"$root/ci/public-api.sh: $name is listed as published, but no published crate is"
done
for name in $only_published; do
  found+=$'\n'"$root/Cargo.toml: $name is published, but ci/public-api.sh does not list it"
done

found+=$'\n'$(jq -r --arg v "$version" --argjson m "$members" --arg at "$root/Cargo.toml" '.deps[]
  | select(.name as $n | $m | index($n))
  | select(.req != $v and .req != "^\($v)" and .req != "=\($v)")
  | "\($at): [workspace.dependencies] requires \(.name) \(.req // "with no version"), not \($v)"' \
  <<<"$manifest")

# Every package of the workspace and under examples/, each once; each run assigned first, so a
# manifest Cargo cannot read stops the check.
json=$workspace
if [ -d "$root/examples" ]; then
  examples=$(find "$root/examples" -name Cargo.toml -not -path '*/target/*' | sort)
  while IFS= read -r example; do
    [ -n "$example" ] || continue
    out=$(meta "$example")
    json+=$'\n'$out
  done <<<"$examples"
fi
deps=$(jq -s -c --argjson m "$members" 'map(.packages[]) | unique_by(.id) | [.[] as $p
  | $p.dependencies[] | select(.name as $n | $m | index($n))
  | . + {from: "\($p.manifest_path): \($p.name)", published: ($p.publish != [])}]' <<<"$json")
found+=$'\n'$(jq -r --arg v "$version" '.[]
  | if (.source // "") | startswith("git+") then
      select(.kind != "dev") | "\(.from) requires \(.name) from git, not \($v)"
    elif .req == "*" and .path != null then
      select(.kind != "dev" and .published) | "\(.from) requires \(.name) by path alone, not \($v)"
    else
      select(.req != "^\($v)" and .req != "=\($v)") | "\(.from) requires \(.name) \(.req), not \($v)"
    end' <<<"$deps")
reqs=$(jq --arg v "$version" 'map(select(.req == "^\($v)" or .req == "=\($v)")) | length' <<<"$deps")

# `|| [ $? -eq 1 ]`: no heading is a finding below, a grep that fails stops the check. A `## x.y.z`
# line inside a code fence counts as a heading, as it does for release.yml's awk; none is there.
heading=$(grep -m 1 -E '^## [0-9]' "$root/CHANGELOG.md" || [ $? -eq 1 ])
[[ $heading == "## $version "* ]] ||
  found+=$'\n'"$root/CHANGELOG.md: newest release section is '${heading:-none}', not '## $version ...'"

found=$(sed '/^$/d' <<<"$found")
if [ -n "$found" ]; then
  echo "$found"
  exit 1
fi
echo "versions: $(grep -c . <<<"$published") published crates and $reqs requirements at $version"
