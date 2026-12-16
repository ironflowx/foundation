#!/usr/bin/env bash
# ci/bash32.sh's fixture. Bash 3.2 refuses an empty array expanded under `set -u`; a newer bash
# expands it to nothing. Started by its shebang, so it fails only if the shim's bash runs it.
set -u
none=()
echo "${none[@]}"
