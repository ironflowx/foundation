#!/usr/bin/env bash
# Usage: ci/no-engine-attribution.sh <dir>...
# D165: SubmitAs::engine by name, backing clippy up where it cannot see: inside ironflowx-core,
# whose own path does not resolve, behind an off feature, and in doc text, in every Rust file
# outside the engine crate and the fixtures. Core's who.rs may name it once in its docs, and use
# it in no code.
# Code is read as tokens. A file's doc text (`///`, `//!`, `/** */`, and a `doc =` string literal,
# `r#doc` and cfg_attr's included) is read raw as one text, prose included, and a block doc twice,
# with and without its line-leading `*`, the larger count per line kept: an `engine` after `::`
# counts, with whitespace, `#`, `>`, `*` (anywhere, not only at a line's start) and comments
# between them skipped. It refuses what it cannot read: a cfg_attr fragment that a walk from a
# `::` reaches after skipping whitespace, `#`, `>`, `*` and complete comments, or that an open
# comment after the `::` spans, since a build may or may not see it (outside a comment, a
# fragment of only whitespace, `#`, `>` and `*` is skipped with them, which hides nothing; a
# comment-only one counts, and inside an open comment any fragment counts), and any `doc =` value
# but one string literal (concat!, include_str!, a macro parameter, another literal). A Markdown
# file is not read: it is an example only where a doc includes it, refused, or where rustdoc
# tests it by hand, which nothing here does. It prunes directories named `target` or `.git` that
# its walk meets (a root given below one is read); none is tracked here.
# A `::engine` counts unless its path goes on in the same line with `::` and a name that starts
# with an alphabetic character or `_`: `base64::engine::general_purpose` passes, and
# `::engine::<>` counts.
# Not seen: a macro that supplies the name (`maker!(engine)` over `SubmitAs::$name()`), which no
# name check sees; core has no `macro_rules!`, and outside core clippy refuses it once expanded
# in code it lints, not in a doctest. Nor a `::` in a `mod x;` declaration's outer docs whose
# `engine` is in `x.rs`'s inner docs, since each file is read alone (a fence there with the whole
# call in `x.rs` is caught); no `mod x;` here carries doc text.
# D184: it refuses an attribute that holds a macro variable (`#[$meta]`, `#![$m]`,
# `#[cfg_attr(x, $m)]`) or whose brackets one supplies (`# $attr`), through which a macro may
# forward a `doc = include_str!(..)` no `#[..]` here shows, and an `include!` of anything but one
# `.rs` string literal or exactly `concat!(env!("OUT_DIR"), "<...>.rs")`, since behind an off
# feature clippy does not lint the file and the walk reads only `.rs` (ci/ban-check refuses both
# for every rule that reads docs, and the second for every rule). Not seen: an `include!` inside
# a doc example, nor a `.rs` file an `include!` or `#[path]` loads from outside the roots, nor a
# `#[path]` naming another extension; every `#[path]` here names a `.rs` file under its crate,
# and the one `include!`, ironflowx-proto's wire.rs, takes the OUT_DIR form.
# It refuses as well a harmless attribute that holds a macro variable (`$(#[$m:meta])*`,
# `#[cfg(feature = $f)]`, `#[doc = concat!("A ", stringify!($n))]`); none is here outside the
# fixtures. Nor does it see an include under another name (`use std::include as inc;`,
# `include_proto!`), nor an attribute whose `#` a macro supplies too (`$p $b` over `#`, `[..]`);
# none is here.
# shortcut: names, not paths. It refuses another type's or module's `engine` (`Harness::engine()`,
# `use base64::engine;`, `use codec::engine::{A, B};`, `use codec::engine::*;`), in code or docs;
# a path going on with a macro variable (`codec::engine::$name`); tokens used as data
# (`stringify!(SubmitAs::engine)`); in docs, a path that goes on after a line break or a comment
# or with a non-alphabetic identifier start (`codec::engine::℘`), a mention in prose or a string
# (`[`SubmitAs::engine`]`), `engine` before a non-alphanumeric identifier character such as a
# combining mark (`engine\u{301}`; a letter such as `enginé` passes), a path whose `::` a cfg_attr
# doc fragment with other text follows (`Stand::` then `#[cfg_attr(x, doc = "..")]`, two docs in
# one cfg_attr among them); and a harmless computed doc (`#![doc = include_str!("../README.md")]`,
# `#[doc = concat!(..)]`). A directory whose name ends in `.rs` stops the scan (exit 2). None is
# in this repo outside the fixtures but who.rs's own one use; upgrade if one ever needs to be.
# shortcut: superlinear walks. A path's walk rescans the cfg_attr ranges at each comment, and each
# match counts its line from the text's start: 246 ms against 25 ms before this walk, for 16,000
# items each documenting `std::io` with one cfg_attr doc. Several `::` on a line can walk the same
# comments, each scanning every later range: cubic, 221 ms at 512 of each against 1,527 ms at
# 1,024. Each continued `::engine` path copies the rest of the doc text: 1,192 ms for 16,000 items
# documenting `base64::engine::general_purpose` (release build). Walk the ranges with a cursor,
# once per comment, and compare in place if a file comes near any of these.
exec "$(dirname "$0")/ban-check/run" engine-attribution "$@"
