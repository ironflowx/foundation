#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, in the code and docs of every Rust file outside the engine crate
# and the fixtures, where clippy cannot see it: inside ironflowx-core, whose own path does not
# resolve, behind an off feature, and in doctests, which clippy does not lint. Core's who.rs may
# name it once in its docs, and use it in no code.
# Code is read as tokens. Doc text (`///`, `//!`, `/** */`, and a `doc =` string literal, `r#doc`
# and cfg_attr's included) is read raw, prose and every branch included, with no model of how
# rustdoc builds an example from it (fences, indent, quotes, hidden lines, owners, cfg_attr), so
# no structure can hide a call: whitespace, a hidden line's `#`, a block quote's `>` and comments
# between `::` and the name are skipped, and each cfg_attr fragment after the `::` is read both
# there and absent. It refuses any other `doc =` value (concat!, include_str!, a macro parameter,
# another literal), since it cannot see what it holds; so a Markdown file, an example only where a
# doc includes it or where rustdoc tests it by hand, which nothing here does, is not read.
# A `::engine` counts where its path ends; `base64::engine::general_purpose` passes, its path
# going on in the same line, and `::engine::<>` counts.
# shortcut: names, not paths. It refuses another type's or module's `engine` (`Harness::engine()`,
# `use base64::engine;`, `use codec::engine::{A, B};`, `use codec::engine::*;`), in code or docs;
# in docs, a path that goes on after a line break or a comment, a mention in prose or a string
# (`[`SubmitAs::engine`]`) and `engine` before a non-ASCII identifier character (`engine\u{301}`);
# and a harmless computed doc
# (`#![doc = include_str!("../README.md")]`, `#[doc = concat!(..)]`). None is in this repo but
# who.rs's own one use; upgrade if one ever needs to be.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
