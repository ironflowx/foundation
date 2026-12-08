#!/usr/bin/env bash
# Usage: ci/no-key-attribution.sh <dir>...
# D36, D191: SubmitAs::key by name, backing clippy up where it cannot see: inside ironflowx-core,
# whose own path does not resolve, behind an off feature, and in doc examples, in every Rust file
# outside the credentials crate (ironflowx-authz), core's who.rs, and the fixtures.
# Code is read as tokens: any `::key` path counts, whoever owns it. A file's doc text (`///`,
# `//!`, `/** */`, hidden `# ` lines, and a `doc =` string literal, `r#doc` and cfg_attr's
# included) is read as rustdoc reads it, and a `::key` in a Rust example counts; prose may name
# the constructor, since rustdoc compiles only examples, and a file an example loads counts.
# It reads no Markdown file: one is an example only where a doc includes it, refused, or where
# rustdoc tests it by hand, which nothing here does.
# What it cannot read and refuses, and how it follows an `include!`, a `#[path]` or a loaded
# file's `mod` into a file its walk skips, is in ci/README.md, "Source ban checks" (D191), with
# the limits there.
# Not seen: a macro that supplies the name (`maker!(key)` over `SubmitAs::$name()`); core has no
# `macro_rules!`.
exec "$(dirname "$0")/ban-check/run" key-attribution "$@"
