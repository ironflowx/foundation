#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, in code, doc examples and Markdown examples, outside the engine
# crate and the fixtures, where clippy cannot see it: inside ironflowx-core, whose own path does
# not resolve, behind an off feature, and in examples clippy does not lint, a README or docs page
# among them. Core's who.rs may show it in one use in its doc examples, and use it in no code.
# It reads a `doc =` value only when it is one string literal (`r#doc` and `r#cfg_attr` too), and
# hidden lines (`# `, or `#` and whitespace) as rustdoc does; it refuses any other `doc =` value
# (concat!, include_str!, a macro parameter, another literal), cfg_attr's included, since it
# cannot see what it holds. It scans every code block of docs and Markdown, whatever its fence,
# both as tokens and as raw text, so no fence, indent or quote can hide a call.
# A `::engine` counts where its path ends, so `base64::engine::general_purpose` passes.
# shortcut: tokens, not paths. It refuses another type's `engine` function (`Harness::engine()`),
# a terminal import of another `engine` (`use base64::engine;`, `use crate::engine as eng;`), a
# non-Rust block that names it (```text, ```sh) and a harmless computed doc
# (`#![doc = include_str!("../README.md")]`, `#[doc = concat!(..)]`), and misses
# `S::engine::<>()` in code, which clippy refuses only when it compiles; none of these is in this
# repo. Upgrade if one ever needs to be.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
