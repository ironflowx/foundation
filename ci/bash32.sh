#!/usr/bin/env bash
# Usage: ci/bash32.sh <command> [<arg>...]
# Runs <command> with macOS's /bin/bash, bash 3.2, first on PATH, so each `#!/usr/bin/env bash`
# script it starts, nested ones too, runs on the bash that ci/check.sh gets on a Mac with no newer
# bash. A CI runner's own bash can be newer, and a newer bash takes what 3.2 refuses: an empty
# array expanded under `set -u`, for one. Fails unless /bin/bash is bash 3.
set -euo pipefail
[ $# -ge 1 ] || { echo "usage: ci/bash32.sh <command> [<arg>...]"; exit 2; }
major=$(/bin/bash -c 'echo "${BASH_VERSINFO[0]}"')
[ "$major" = 3 ] || { echo "bash32: /bin/bash is bash $major, not bash 3"; exit 2; }
shim=$(mktemp -d)
trap 'rm -rf "$shim"' EXIT
ln -s /bin/bash "$shim/bash"
PATH="$shim:$PATH" "$@"
