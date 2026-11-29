#!/usr/bin/env bash
# Usage: ci/crate-licenses.sh <dir> <LICENSE>
# Fails if a published crate in <dir>/*/ (Cargo's `publish` is not `false`, set or inherited)
# packages no `LICENSE` at its root, as `cargo package --list` shows it, or one whose text is not
# <LICENSE>'s: a crates.io archive carries no file from outside its crate, so each crate keeps a
# copy of the root licence, or a symlink to it.
# Refused, and not in this repo: the licence under another name (`LICENSE-MIT`, `COPYING`), or
# brought in by `license-file` from outside the crate directory.
set -euo pipefail
dir=$1
license=$2

status=0
for manifest in "$dir"/*/Cargo.toml; do
  crate=$(dirname "$manifest")
  # Cargo reports the manifest's path with every symlink resolved.
  real="$(cd "$crate" && pwd -P)/Cargo.toml"
  # `[]` is unpublished, workspace inheritance included. `-e` fails when jq finds no such crate,
  # so a failed lookup stops the check instead of skipping the crate.
  unpublished=$(cargo metadata --locked --no-deps --format-version 1 --manifest-path "$manifest" |
    jq -er --arg path "$real" 'first(.packages[] | select(.manifest_path == $path))
      | .publish == [] | tostring')
  [ "$unpublished" = true ] && continue
  # So a fixture that must pass can show it was checked, not skipped as unpublished.
  echo "checked: $manifest"
  # Assigned first, so cargo's exit status counts.
  files=$(cargo package --list --locked --allow-dirty --manifest-path "$manifest")
  if ! grep -qx LICENSE <<<"$files"; then
    echo "$manifest: no LICENSE in its package"
    status=1
  elif ! cmp -s "$crate/LICENSE" "$license"; then
    echo "$manifest: its LICENSE is not the text of $license"
    status=1
  fi
done
exit $status
