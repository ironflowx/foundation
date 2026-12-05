#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name outside the engine and core's who.rs, where clippy cannot see it:
# inside ironflowx-core, whose own path does not resolve, and in code behind an off feature.
# shortcut: like ci/no-key-attribution.sh it skips doc examples, which clippy does not lint either,
# so a doctest outside the engine may call it; upgrade if one ever needs to show the engine's maker.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
