#!/usr/bin/env bash
# ci/bash32.sh's fixture. Started by its shebang, so the bash first on PATH runs it. Bash before
# 4.4, 3.2 among them, refuses an empty array expanded under `set -u`; bash 5.2 takes it. The
# declaration is checked first, as bash 3.2 gives the same error for an array that is not set.
set -u
none=()
declare -p none >/dev/null || exit 2
echo "${none[@]}"
