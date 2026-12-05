#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, backing clippy up where it cannot see: inside ironflowx-core,
# whose own path does not resolve, behind an off feature, and in doc text, in every Rust file
# outside the engine crate and the fixtures. Core's who.rs may name it once in its docs, and use
# it in no code.
# Code is read as tokens. A file's doc text (`///`, `//!`, `/** */`, and a `doc =` string literal,
# `r#doc` and cfg_attr's included) is read raw as one text, prose included: an `engine` after `::`
# counts, with whitespace, `#`, `>`, a line-leading `*` and comments between them skipped. It
# refuses what it cannot read: a cfg_attr fragment with text reached after a `::`, or inside a
# comment after one, since a build may or may not see it (one of trivia alone is skipped as
# trivia, which hides nothing either way), and any `doc =` value but one string literal
# (concat!, include_str!, a macro parameter, another literal). A Markdown file is not read: it is
# an example only where a doc includes it, refused, or where rustdoc tests it by hand, which
# nothing here does.
# A `::engine` counts where its path ends; `base64::engine::general_purpose` passes, its path
# going on in the same line, and `::engine::<>` counts.
# Not seen: a macro that supplies the name (`maker!(engine)` over `SubmitAs::$name()`), which no
# name check sees; core has no `macro_rules!`, and outside core clippy refuses it once expanded
# in code it lints, not in a doctest. Nor a doctest split between a `mod x;` declaration's outer
# docs and `x.rs`'s inner ones, since each file is read alone; no `mod x;` here carries doc text.
# shortcut: names, not paths. It refuses another type's or module's `engine` (`Harness::engine()`,
# `use base64::engine;`, `use codec::engine::{A, B};`, `use codec::engine::*;`), in code or docs;
# in docs, a path that goes on after a line break or a comment, a mention in prose or a string
# (`[`SubmitAs::engine`]`), `engine` before a non-ASCII identifier character (`engine\u{301}`),
# any path whose `::` a cfg_attr doc fragment follows (`Stand::` then `#[cfg_attr(x, doc = "..")]`,
# two docs in one cfg_attr among them); and a harmless computed doc
# (`#![doc = include_str!("../README.md")]`, `#[doc = concat!(..)]`). None is in this repo but
# who.rs's own one use; upgrade if one ever needs to be.
# shortcut: one path's walk rescans the cfg_attr ranges at each comment, and each match counts its
# line from the text's start: quadratic, 246 ms against 25 ms for 16,000 items with a cfg_attr
# doc each; walk the ranges with a cursor if a file comes near that.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
