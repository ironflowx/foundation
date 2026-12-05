#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, backing clippy up where it cannot see: inside ironflowx-core,
# whose own path does not resolve, behind an off feature, and in doc text, in every Rust file
# outside the engine crate and the fixtures. Core's who.rs may name it once in its docs, and use
# it in no code.
# Code is read as tokens. A file's doc text (`///`, `//!`, `/** */`, and a `doc =` string literal,
# `r#doc` and cfg_attr's included) is read raw as one text, prose included: an `engine` after `::`
# counts, with whitespace, `#`, `>`, `*` (anywhere, not only at a line's start) and comments
# between them skipped. It refuses what it cannot read: a cfg_attr fragment that a walk from a
# `::` reaches after skipping whitespace, `#`, `>` and `*`, or that a comment after the `::`
# spans, since a build may or may not see it (a fragment of only those characters is skipped with
# them, which hides nothing; a comment-only one counts), and any `doc =` value but one string
# literal (concat!, include_str!, a macro parameter, another literal). A Markdown file is not
# read: it is an example only where a doc includes it, refused, or where rustdoc tests it by hand,
# which nothing here does. It skips files under a directory named `target` or `.git`, at any
# depth; none is tracked here.
# A `::engine` counts where its path ends; `base64::engine::general_purpose` passes, its path
# going on in the same line, and `::engine::<>` counts.
# Not seen: a macro that supplies the name (`maker!(engine)` over `SubmitAs::$name()`), which no
# name check sees; core has no `macro_rules!`, and outside core clippy refuses it once expanded
# in code it lints, not in a doctest. Nor a `::` in a `mod x;` declaration's outer docs whose
# `engine` is in `x.rs`'s inner docs, since each file is read alone (a fence there with the whole
# call in `x.rs` is caught); no `mod x;` here carries doc text.
# shortcut: names, not paths. It refuses another type's or module's `engine` (`Harness::engine()`,
# `use base64::engine;`, `use codec::engine::{A, B};`, `use codec::engine::*;`), in code or docs;
# in docs, a path that goes on after a line break or a comment, a mention in prose or a string
# (`[`SubmitAs::engine`]`), `engine` before a non-ASCII identifier character (`engine\u{301}`),
# a path whose `::` a cfg_attr doc fragment with other text follows (`Stand::` then
# `#[cfg_attr(x, doc = "..")]`, two docs in one cfg_attr among them); and a harmless computed doc
# (`#![doc = include_str!("../README.md")]`, `#[doc = concat!(..)]`). None is in this repo but
# who.rs's own one use; upgrade if one ever needs to be.
# shortcut: two quadratic walks. A path's walk rescans the cfg_attr ranges at each comment, and
# each match counts its line from the text's start: 246 ms against 25 ms before this walk, for
# 16,000 items each documenting `std::io` with one cfg_attr doc. Each continued `::engine` path
# copies the rest of the doc text: 1,192 ms for 16,000 items documenting
# `base64::engine::general_purpose` (release build). Walk the ranges with a cursor and compare in
# place if a file comes near either.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
