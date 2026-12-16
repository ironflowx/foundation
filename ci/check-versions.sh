#!/usr/bin/env bash
# Usage: ci/check-versions.sh <root>
# Fails unless, for the workspace at <root>:
# - its published crates are exactly those <root>/ci/published lists, one name a line (so the
#   facade cannot drop out unseen), each at the workspace version, `[workspace.package]`'s, which
#   carries no build metadata and is also the first `version = "x.y.z"` line of Cargo.toml, as
#   ci/release.sh reads it;
# - every requirement on a workspace crate names exactly that version (`x.y.z`, `^x.y.z` or
#   `=x.y.z`): each `[workspace.dependencies]` entry, used or not, and each dependency of the
#   workspace's packages and of every package under <root>/examples (links followed, `target`
#   directories under it skipped);
# - CHANGELOG.md's first `## <digit>` heading is `## <version> - <title>`, the section the release
#   reads, in D183's form.
# Skipped, as naming no version on purpose: a path-only requirement (`*`) of an unpublished
# package, or a published crate's on itself as a dev-dependency, which Cargo strips when it
# packages; and a git requirement of an unpublished package's dev-dependency (none since D187,
# which moved the behaviors' v0.5.0 client to ci/client-05, outside the workspace).
# A path dependency that writes a wildcard (`*`, `x`, `X`) is not path-only: Cargo reports both as
# `*`, so the manifests are read for it. A `[workspace.dependencies]` requirement, the root's and
# each example workspace's, is compared as Cargo reads it: spaces after an operator and each
# comparator's build metadata (`+...`) dropped.
# shortcut: tomllib reads TOML 1.0, so a manifest only TOML 1.1 allows (a multi-line inline table)
# is refused although Cargo takes it; none here is. Upgrade when tomllib reads 1.1.
# Needs `jq`, and Python 3.11 or later for `tomllib`: Cargo reports neither the workspace's own
# version nor an unused `[workspace.dependencies]` entry.
set -euo pipefail
root=$1
python3 -c 'import tomllib' 2>/dev/null ||
  { echo "check-versions: needs python3 3.11 or later (tomllib)"; exit 2; }

# A workspace's version and every [workspace.dependencies] entry, as Cargo's TOML reads them; a
# requirement loses the ASCII spaces around each comparator and after its operator, and its
# well-formed build metadata, so any other blank or `+` is left to differ.
workspace_toml() {
  python3 -c '
import json, re, sys, tomllib
def norm(req):
    parts = [re.sub(r"^([=^~<>]*) *", r"\1", p.strip(" ")) for p in req.split(",")]
    return ",".join(re.sub(r"\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*$", "", p) for p in parts)
ws = tomllib.load(open(sys.argv[1], "rb")).get("workspace", {})
deps = []
for key, d in ws.get("dependencies", {}).items():
    d = {"version": d} if isinstance(d, str) else d
    req = d.get("version")
    deps.append({"name": d.get("package", key), "req": norm(req) if isinstance(req, str) else req})
print(json.dumps({"version": ws.get("package", {}).get("version"), "deps": deps}))
' "$1"
}
# Each [workspace.dependencies] entry on a member of <root>'s workspace that is not exact.
workspace_reqs() {
  jq -r --arg v "$version" --argjson m "$members" --arg at "$1" '.deps[]
    | select(.name as $n | $m | index($n))
    | select(.req != $v and .req != "^\($v)" and .req != "=\($v)")
    | "\($at): [workspace.dependencies] requires \(.name) \(.req // "with no version"), not \($v)"' \
    <<<"$2"
}
manifest=$(workspace_toml "$root/Cargo.toml")
version=$(jq -r '.version // empty' <<<"$manifest")
[ -n "$version" ] || { echo "$root/Cargo.toml: no [workspace.package] version"; exit 1; }
found=""
# Cargo drops build metadata from every requirement it reports, so none could name this version.
[[ $version != *+* ]] ||
  found+=$'\n'"$root/Cargo.toml: workspace version $version has build metadata, which no release carries"
released=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
released=${released%%$'\n'*}
[ "$released" = "$version" ] ||
  found+=$'\n'"$root/Cargo.toml: ci/release.sh reads version ${released:-none}, not $version"

meta() { cargo metadata --offline --no-deps --format-version 1 --manifest-path "$1"; }
workspace=$(meta "$root/Cargo.toml")
members=$(jq -c '[.packages[].name]' <<<"$workspace")
found+=$'\n'$(jq -r --arg v "$version" '.packages[] | select(.publish != [] and .version != $v)
  | "\(.manifest_path): \(.name) is at \(.version), not the workspace version \($v)"' <<<"$workspace")

# The published crates against ci/published, the list ci/public-api.sh snapshots.
# A line that is not one name is a finding, and left out of the comparison.
lines=$(grep -v -e '^#' -e '^$' "$root/ci/published" || [ $? -eq 1 ])
bad=$(grep -v -x -E '[A-Za-z0-9_-]+' <<<"$lines" | sed '/^$/d' || [ $? -eq 1 ])
[ -z "$bad" ] || found+=$'\n'"$root/ci/published: '${bad%%$'\n'*}' is not one crate name"
listed=$(grep -x -E '[A-Za-z0-9_-]+' <<<"$lines" | sort || [ $? -eq 1 ])
for name in $(uniq -d <<<"$listed"); do
  found+=$'\n'"$root/ci/published: $name is listed more than once"
done
listed=$(uniq <<<"$listed")
published=$(jq -r '.packages[] | select(.publish != []) | .name' <<<"$workspace" | sort)
count=$(jq '[.packages[] | select(.publish != [])] | length' <<<"$workspace")
only_listed=$(comm -23 <(echo "$listed") <(echo "$published"))
only_published=$(comm -13 <(echo "$listed") <(echo "$published"))
for name in $only_listed; do
  found+=$'\n'"$root/ci/published: $name is listed as published, but no published crate is"
done
for name in $only_published; do
  found+=$'\n'"$root/Cargo.toml: $name is published, but ci/published does not list it"
done

out=$(workspace_reqs "$root/Cargo.toml" "$manifest")
found+=$'\n'$out

# Every package of the workspace and under examples/, each once; each run assigned first, so a
# manifest Cargo cannot read stops the check.
json=$workspace
if [ -d "$root/examples" ]; then
  # Relative to examples/, so a `target` above it in <root> skips nothing. A link loop is skipped
  # (BSD find) or stops the check (GNU find), never followed for ever.
  examples=$(cd "$root/examples" && find -L . -name target -prune -o -name Cargo.toml -print | sort)
  while IFS= read -r example; do
    [ -n "$example" ] || continue
    out=$(meta "$root/examples/${example#./}")
    json+=$'\n'$out
  done <<<"$examples"
  # An example's own workspace is held to the same rule, as its members inherit from it.
  list=$(jq -s -r --arg r "$(jq -r .workspace_root <<<"$workspace")" \
    'map(.workspace_root) | unique | .[] | select(. != $r)' <<<"$json")
  while IFS= read -r at; do
    [ -n "$at" ] || continue
    toml=$(workspace_toml "$at/Cargo.toml")
    out=$(workspace_reqs "$at/Cargo.toml" "$toml")
    found+=$'\n'$out
  done <<<"$list"
fi
list=$(jq -s -r 'map(.packages[].manifest_path) | unique | .[]' <<<"$json")
# A fixture can list no package. Bash 3.2, macOS's, refuses an empty array under `set -u`, so
# the list is expanded only when it has an item.
paths=()
while IFS= read -r path; do [ -z "$path" ] || paths+=("$path"); done <<<"$list"
# Each manifest's dependency keys that write a wildcard, `*`, `x` or `X`, in any table. Not scoped
# by table on purpose: a key starred only in a table Cargo ignores (a redundant `dev_dependencies`)
# makes its path-only requirement a finding, the strict side; edition 2024 refuses those tables.
starred=$(python3 -c '
import json, sys, tomllib
out = {}
for path in sys.argv[1:]:
    m = tomllib.load(open(path, "rb"))
    tables = [m] + list(m.get("target", {}).values())
    out[path] = sorted({key for t in tables for s in ("dependencies", "dev-dependencies",
        "build-dependencies", "dev_dependencies", "build_dependencies")
        for key, d in t.get(s, {}).items()
        if isinstance(d, dict) and str(d.get("version", "")).strip() in ("*", "x", "X")})
print(json.dumps(out))
' ${paths[@]+"${paths[@]}"})
deps=$(jq -s -c --argjson m "$members" --argjson s "$starred" 'map(.packages[]) | unique_by(.id)
  | [.[] as $p | $p.dependencies[] | select(.name as $n | $m | index($n))
  | . + {from: "\($p.manifest_path): \($p.name)", published: ($p.publish != []),
    own: (.name == $p.name), starred: ((.rename // .name) as $k | $s[$p.manifest_path] | index($k))}]' \
  <<<"$json")
found+=$'\n'$(jq -r --arg v "$version" '.[]
  | if (.source // "") | startswith("git+") then
      select(.published or .kind != "dev") | "\(.from) requires \(.name) from git, not \($v)"
    elif .req == "*" and .path != null and .starred == null then
      select(.published and (.kind != "dev" or (.own | not)))
      | "\(.from) requires \(.name) by path alone, not \($v)"
    else
      select(.req != "^\($v)" and .req != "=\($v)") | "\(.from) requires \(.name) \(.req), not \($v)"
    end' <<<"$deps")
reqs=$(jq --arg v "$version" 'map(select(.req == "^\($v)" or .req == "=\($v)")) | length' <<<"$deps")

# `|| [ $? -eq 1 ]`: no heading is a finding below, a grep that fails stops the check. A `## x.y.z`
# line inside a code fence counts as a heading, as it does for release.yml's awk; none is there.
# Passed, as no title is checked further: a title that is itself a dash (`## 0.6.0 - -`) or starts
# with a zero-width space; no heading here has either.
heading=$(grep -m 1 -E '^## [0-9]' "$root/CHANGELOG.md" || [ $? -eq 1 ])
[[ $heading == "## $version - "[![:space:]]* ]] ||
  found+=$'\n'"$root/CHANGELOG.md: newest release section is '${heading:-none}', not '## $version - <title>'"

found=$(sed '/^$/d' <<<"$found")
if [ -n "$found" ]; then
  echo "$found"
  exit 1
fi
echo "versions: $count published crates and $reqs requirements at $version"
