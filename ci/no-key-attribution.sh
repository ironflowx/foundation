#!/usr/bin/env bash
# Usage: ci/no-key-attribution.sh <dir>...
# D36, D184: SubmitAs::key by name, backing clippy up where it cannot see: inside ironflowx-core,
# whose own path does not resolve, behind an off feature, and in doc examples, in every Rust file
# outside the credentials crate (ironflowx-authz), core's who.rs, and the fixtures.
# Code is read as tokens: any `::key` path counts, whoever owns it. A file's doc text (`///`,
# `//!`, `/** */`, hidden `# ` lines, and a `doc =` string literal, `r#doc` and cfg_attr's
# included) is read as rustdoc reads it, and a `::key` in a Rust example counts; prose may name
# the constructor, since rustdoc compiles only examples. It refuses what it cannot read: any
# `doc =` value but one string literal (concat!, include_str!, a macro parameter), an attribute
# that holds a macro variable or whose brackets one supplies (`#[$meta]`, `# $attr`), through
# which a macro may forward one, and an `include!` of anything but one string literal naming a
# file this walk reads (a `.rs` file under a root, outside what it skips) or exactly
# `concat!(env!("OUT_DIR"), "<...>.rs")`, since behind an off feature clippy does not lint it.
# A Markdown file is not read: it is an example only where a doc includes it, refused, or where
# rustdoc tests it by hand, which nothing here does.
# Not seen: a macro that supplies the name (`maker!(key)` over `SubmitAs::$name()`); core has no
# `macro_rules!`. Nor an `include!` inside a doc example, nor a file a `#[path]` loads from
# outside the roots or with another extension; every `#[path]` here names a `.rs` file under its
# crate, and the one `include!`, ironflowx-proto's wire.rs, takes the OUT_DIR form.
# It refuses as well a harmless attribute that holds a macro variable (`$(#[$m:meta])*`,
# `#[cfg(feature = $f)]`, `#[doc = concat!("A ", stringify!($n))]`); none is here outside the
# fixtures. Nor does it see an include under another name (`use std::include as inc;`,
# `include_proto!`), nor an attribute whose `#` a macro supplies too (`$p $b` over `#`, `[..]`);
# none is here.
exec "$(dirname "$0")/ban-check/run" key-attribution "$@"
