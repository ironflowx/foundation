#!/usr/bin/env bash
# Usage: ci/crate-licenses.sh <dir> <LICENSE>
# Fails if the archive `cargo package` makes of a published member of the workspace at <dir>
# (Cargo's `publish` is not `false`, set or inherited) holds no `LICENSE` at its root, or one
# whose text is not <LICENSE>'s. It reads the archive's own entry, whatever put it there: a copy,
# a symlink, `license-file` or a `readme` of that name. This repo keeps a copy of the root licence
# in each crate's directory.
# Refused, and not in this repo: the licence under another name (`LICENSE-MIT`, `LICENSE.md`,
# `LICENSE.txt`, `LICENCE`, `COPYING`).
# Passes locally only: an untracked `LICENSE`, packaged under `--allow-dirty`; a CI checkout has
# none.
set -euo pipefail
dir=$1
license=$2
# Checked first: a missing reference would read as every crate's text being wrong.
[ -f "$license" ] || { echo "$license: no licence to compare with"; exit 2; }

# Cargo's members, path dependencies it adds included, not a glob of directories. `[]` is
# unpublished. One line per crate: its name and version.
crates=$(cargo metadata --locked --no-deps --format-version 1 --manifest-path "$dir/Cargo.toml" |
  jq -r '.packages[] | select(.publish != []) | "\(.name) \(.version)"')
[ -n "$crates" ] || { echo "$dir: no published crate"; exit 2; }
packages=()
while read -r name _; do packages+=(-p "$name"); done <<<"$crates"

# A fresh target directory, so no archive left by an earlier run stands in.
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
# One call for every crate: Cargo resolves each against the others, unpublished versions included.
# crates.io, where ci/release.sh publishes: a crate whose `publish` names only other registries
# stops the check, as it would the release.
CARGO_TARGET_DIR=$out cargo package --locked --no-verify --allow-dirty -q --registry crates-io \
  --manifest-path "$dir/Cargo.toml" "${packages[@]}"

status=0
while read -r name version; do
  # So a fixture that must pass can show it was checked, not skipped as unpublished.
  echo "checked: $name"
  archive=$out/package/$name-$version.crate
  # Assigned first, so tar's exit status counts.
  entries=$(tar -tzf "$archive")
  if ! grep -qx "$name-$version/LICENSE" <<<"$entries"; then
    echo "crate '$name': no LICENSE in its package"
  elif ! tar -xOzf "$archive" "$name-$version/LICENSE" | cmp -s - "$license"; then
    echo "crate '$name': its packaged LICENSE is not the text of $license"
  else
    continue
  fi
  # One assignment for both findings, so a fixture of either fails without it.
  status=1
done <<<"$crates"
exit $status
