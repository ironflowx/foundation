#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, in code, doc examples (concat! literals and hidden lines as
# rustdoc reads them) and Markdown examples, outside the engine crate and the fixtures, where
# clippy cannot see it: inside ironflowx-core, whose own path does not resolve, behind an off
# feature, and in examples clippy does not lint, a README or docs page a crate includes among them.
# Core's who.rs may show it in one use in its doc examples, and use it in no code.
# A `::engine` counts where its path ends, so `base64::engine::general_purpose` passes.
# shortcut: tokens, not paths. It refuses another type's `engine` function (`Harness::engine()`)
# and a terminal import of another `engine` (`use base64::engine;`, `use crate::engine as eng;`),
# and misses `S::engine::<>()`, which clippy refuses only in compiled code; none of these is in
# this repo. Upgrade if one ever needs to be.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
