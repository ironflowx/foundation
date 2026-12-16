#!/usr/bin/env bash
# ci/bash32.sh's fixture. Bash 3.2 refuses an empty array expanded under `set -u`; a newer bash
# expands it to nothing. Started by its shebang, so the bash first on PATH runs it, and it fails
# only where that bash is 3.2. The array is declared, else any bash fails with the same words.
set -u
none=()
declare -p none >/dev/null || exit 2
echo "${none[@]}"
