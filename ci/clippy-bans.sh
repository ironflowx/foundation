#!/usr/bin/env bash
# Usage: ci/clippy-bans.sh <repo-root>
exec "$(dirname "$0")/ban-check/run" clippy "$@"
