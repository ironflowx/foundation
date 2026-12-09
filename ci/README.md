# CI checks

`.github/workflows/ci.yml` runs these on every PR. The `main` ruleset requires each job but `soak`.
Every check script here, except the snapshot comparison in `public-api.sh`, has a fixture it must
reject. Fixtures can be dedicated files under `fixtures/` or builds configured to trigger the
check. `must-reject.sh` checks that each fixture fails for the expected reason.

### Source ban checks

The event-clock, engine-event, key-attribution, engine-attribution, digest-codec, and Clippy config checks use
`ci/ban-check` to read their inputs and report violations. Run the helper fixtures with
`cargo test --locked --manifest-path ci/ban-check/Cargo.toml`.

Rust checks match complete identifiers and token sequences, including in code behind disabled
features. `from_event_clock_backup` is a different identifier. Two uses of `from_event_clock`
on the same line count twice. Whitespace and comments can separate tokens, so
`Self:: /* comment */ key` still matches the key-attribution rule.

For the engine-event check, an import or use of `engine_event` counts in a Rust example in
a doc comment or a Markdown file the check scans. Ignored examples and hidden setup lines
count too. Explanatory prose, ordinary comments, and string literals may name the function.
Rust examples written in a literal `#[doc = "..."]` attribute follow the same rule as `///` examples.
The key-attribution check reads Rust examples in doc text as the engine-event check does: a `::key` path in one counts, and prose may name the constructor. Both read an item's docs as rustdoc 1.100 builds them, from its source (`rustc_ast`'s `beautify_doc_string`, `rustc_resolve`'s unindent, `librustdoc`'s `LangString`):
- each doc string cleaned as rustc cleans it: a first line of stars and a last one go, and where every line's first non-blank is a `*` in one column, the blanks before it go, and in a block doc that `*` too where a space or another `*` follows it or nothing does; a `doc =` value's lines are mapped to the source lines they come from, through `\n`, `\x0a` and `\u{a}` escapes and escaped line ends, a line one opens starting past it;
- an item's outer docs joined with the inner docs that open its body, found past its head's delimited groups and generics (a const argument's braces, a comparison in one or in a macro's parentheses, a macro's braces, an array type's length); an inner doc followed by an outer one as two items' docs; an item's inner docs never joined to the docs before it;
- unindented by the least indent of a non-blank line, a `doc =` value's counted one more beside doc comments;
- each cfg atom both holding and not, and each cfg_attr predicate evaluated from its atoms with `all`, `any` and `not`, so one predicate switches every fragment it guards and `alt` and `not(alt)` never both fail; an atom is named by what it means (`r#alt` is `alt`, `r"x"` and `"\x78"` are `"x"`), and `true` and `false` are constants; an identifier is not normalized to NFC, so `café` spelled two ways is two atoms, and a fence they guard may be read as code where no build compiles it (more than ten atoms on one item are refused as a doc value it cannot read, at the first line of the first conditional attribute);
- Markdown with rustdoc's extensions, so a footnote's example is a test;
- a fence's tags as rustdoc's `TagIterator` splits them: on `,`, spaces and tabs, a quoted tag as one tag, a `(..)` note ending the tag before it, a `{..}` block of classes and `key=value`s dropping the tag before it, and a string it cannot parse (an unclosed quote, `(` or `{`, a stray character) making the block no test;
- and a block as Rust unless a tag says otherwise: an unknown tag (an error code included) makes it another language's unless `rust`, or a Rust tag after it, says Rust; `no_run`, `ignore`, `should_panic` and `ignore-…` say Rust only with no unknown tag before them, and otherwise undo an earlier `rust` (`rust,example,no_run` is no test); `compile_fail`, `test_harness` and `standalone_crate` say Rust with no unknown tag before them; `custom` makes the block no test; a tag starting `edition` says neither, nor, in item docs, `rust2015` to `rust2024` and `rustfuture`, which rustdoc ignores there (they choose no edition), and a Markdown file rustdoc tests reads as unknown tags.

The event-clock and digest-codec checks skip documentation, including examples.
What the checks cannot read, they refuse (D191). The key-attribution, engine-event and engine-attribution checks refuse a `doc =` value other than one string literal, an attribute a macro variable supplies whole (`#[$meta]`, `#![$m]`, `#[cfg_attr(x, $m)]`, `# $attr`), through which a macro may forward one, the docs of an item whose head a macro variable other than `$crate` opens before `::` (its two `:` side by side), whatever its body and whether a build holds those docs, since the variable may be a keyword or a path's first name: as `impl`, `$k ::api::ty!() $body` is an impl whose body's inner docs, the source's or the macro's, join its outer ones; as a crate's name, `$m ::generate! {}` is a macro call, whose docs end with it. They refuse alike the docs before a macro repetition (`$(#[allow($l)])? $k ::api::W $body`), which may hold an attribute before such a head, and the docs a `)`, `]` or `}` closes before a body or a `,`, a repetition's (`$(/// ..` then `#[allow($l)])?`) or another group's, since a macro may put them before any item, whose inner docs they then join (`document!([/** ``` */] pub fn f() { //! .. })`); a `,` or `;` ends a field's docs, which no body joins, so a macro that forwards docs a `,` or `;` ends (`($d:tt $e:tt, $i:item)`) is not refused. Such a head is refused even where no reading joins docs (a macro call, a body holding only `#![allow(..)]`, a doc no build holds), and so is a field's, a match arm's or a macro matcher's (`/// ..` over a field typed `$m::Value`, or before a matcher's `$($t:tt)*`), since the check does not tell an item's head from theirs, and so are docs a `)`, `]` or `}` closes where nothing joins them (`stringify!(/// .. word)`, a macro call's input, a last field with no `,` after it). Docs in a macro's input are read as docs: a Rust example in `stringify!(/// ..)` is checked, though rustdoc compiles none. These three checks also count an `include!`, a `#[path]` or a `mod` file in a Rust example; a macro matcher's `$(#[$m:meta])*` binds an attribute and forwards none. Every check follows what a Rust file loads, since behind an off feature clippy does not lint it, resolving it as rustc does: an `include!` of one string literal, in code or in an attribute's value (`#[must_use = include!(..)]`), from the file's directory, a `#[path]` (`cfg_attr`'s included, or an inline module's inner `#![path]`) from the directory of the inline modules around it, and, in a file loaded by `include!` or `#[path]`, or inside an inline module a `#[path]` moves, each `mod` file. A `#[path]` a `cfg_attr` supplies may be absent, so the module also loads by its name, and an inline module such a `#[path]` may move, from outside or by an inner `#![cfg_attr(.., path = ..)]`, has no one directory (its loads are refused). A file loaded by `include!` or `#[path]` owns its directory, as a crate root or a `mod.rs` does. A file the walk reads may own its directory too, or be a `mod` file whose inline modules and `mod` files sit under its name, which neither its name nor its place tells (a `build.rs` with `build = false`, a module named `main`, a module in `tests`), so both readings count. A file-level `#![path]` in a `mod` file, before its first item (past a byte order mark and a shebang line), makes it own its directory, as rustc reads it (a conditional one, both readings); an inline module's inner one moves it only at the start of its body; one in a macro's input (`stringify!(#![path = "x"])`) is neither's. A walked file's own `mod` files are the walk's where the walk reads them, its roots absolute or relative (a `..` in one makes another spelling), or skips them as an exempt path of their own crate, spelled where it lies, by no link (a path exempt outside `crates/`, as `docs` is for prose, is no crate's, so a `mod` there is loaded); one an inline module's `#[path]` moves, and a loaded file's, are loaded, since another crate may compile them, without the exemption or allowance; one past a directory link, which the walk does not follow, or in a directory it prunes (the fixtures), is loaded. A regular file where a module's directory would be (`rustc main.rs` leaves `main`) holds no module; any other failed lookup stops the scan. rustc names a module's file by its name in NFC, which this check does not form, so a `mod` whose file its non-ASCII name would name is refused, as is any `mod` inside an inline module so named that no `#[path]` gives a directory; a `#[path]` names the file itself (`#[path = "safe.rs"] mod café;` loads). A link is read where it is named: the name a load spells must end in `.rs`, as must the file it leads to, and a file reached through two directories loads its `mod` files from each. A lookup that fails (a directory it cannot search, a link loop) stops the scan, exit 2. A `.rs` file found there that its walk reads passes; one its walk skips (an exempt crate's, a fixture's), or one it reads with a path allowance (the two clock helpers, core's `who.rs`), is checked under the same rule, without the allowance, as part of the crate that loads it, each finding once; anything else is refused: a missing file (a missing `mod` file, which no build compiles, aside), another extension (a dotfile `.rs` has none), one under `target` or `.git`, any other value, a `mod` an attribute a macro fills in may move (`#[$m] mod x;`, or one inside `#[$m] mod outer { .. }`), an inline module with both an outer and an inner `#[path]`, an `include` renamed by `use .. as`. Exactly `concat!(env!("OUT_DIR"), "<…>.rs")`, a build script's generated code, passes. Not seen: another macro that expands to `include!` (`include_proto!`), an attribute whose `#` a macro supplies as well (`$p $b`), a fence a `mod x;` declaration's docs open whose call is in `x.rs`'s inner docs, since each file's docs are read alone, and a Cargo target or build script whose root a `path` or `build` puts in another package's directory (`[[bin]] path = "../ironflowx-authz/src/x.rs"`, `build = "../ironflowx-authz/build.rs"`), whose root and `mod` files take that package's exemption, since a crate is told by where its files lie. None is here outside the fixtures; the one `include!`, `ironflowx-proto`'s `wire.rs`, takes the `OUT_DIR` form, each `#[path]` names a `.rs` file, and no `Cargo.toml` gives a target a `path` or a package a `build`.
The engine-attribution check backs clippy up where clippy cannot see: inside core, behind an off feature, and in doc text. It reads Rust code as tokens and each item's doc text raw as one text (a module's outer and inner docs joined), prose included (a block doc with and without its line-leading `*`), skipping whitespace, `#`, `>`, `*` and comments between `::` and the name; it refuses what it cannot read, with its own message for a `doc =` value other than one string literal (a `concat!`, an `include_str!`, a macro parameter), and as a match for a cfg_attr fragment that a walk from a `::` reaches after skipping whitespace, `#`, `>`, `*` and complete comments, or that an open comment after the `::` spans, which a build may or may not see (outside a comment, a fragment of only whitespace, `#`, `>` and `*` is skipped, which hides nothing); it matches `::engine` unless its path goes on in the same line with `::` and a name starting with an alphabetic character or `_`, so `base64::engine::general_purpose` passes, and allows core's `who.rs` one use in its docs and none in code. It does not see a macro that supplies the name, which clippy refuses outside core in code it lints, not in a doctest, nor a `::` in a `mod x;` declaration's docs whose `engine` is in its file, nor files under a directory named `target` or `.git` its walk meets; the rest of what it misses or wrongly refuses is listed on the script.

A required Clippy path must appear as a ban in the TOML `disallowed-methods` array. Field order
and formatting may vary. A matching path under another key or inside a multiline string
does not satisfy the requirement.
Every config in the repository outside `ci/fixtures` must carry the bans, whatever inherits it: the root's, a crate's, a standalone example's or CI tool's, or one in a directory such as `crates/`. A crate's own config does not carry the ban of the one call it may make, and that crate must have one, or it inherits the ban. Any discovered config,
including a symlink, must resolve to a readable regular file. A dangling link fails the check.

Compare the parsed authz and execution Clippy configs with core's, allowing each copy its
designated omission. Reordering bans, changing whitespace, or adding a comment is harmless.
A duplicate or missing ban, a changed reason or `allow-invalid` value, or a change to an
unrelated setting fails the copy check.

A completed check exits 0 when it passes and 1 when it finds a violation. An incomplete check
exits 2, even if it already found a violation. This includes errors reading an input or writing
the report. A path allowance holds for a file the walk reads where it lies: a link to it, or a
file reached through a linked directory, has none. The report is written once the scan is
complete, so a scan that fails before it (an input it cannot read) prints only its error; a
failed write may leave part of the report. A successful scan with zero matches returns a count of zero.

The existing `purity` job runs the helper fixtures on Linux and macOS. The fixtures cover a directory
passed as a file, an unreadable file, zero matches, two matches on one line, names in comments
and literals, a ban-shaped line inside a TOML multiline string, and a broken output pipe. Linux also tests a full disk by writing the report to `/dev/full`.

### Running the checks

`ci/check.sh` runs every job below but `soak` locally, in order, and stops at the first failure: run it
before you push. `git config core.hooksPath .githooks` makes `git push` run it. Over SSH, also
`git config core.sshCommand 'ssh -o ServerAliveInterval=30'`: GitHub closes the push's connection
while the checks run, and git then dies of SIGPIPE with nothing pushed, so the hook refuses an SSH
push without keepalives. The root
`Makefile` names these commands; `make` lists them.

A release is `make release VERSION=X.Y.Z` (`ci/release.sh`): from a clean `main` that matches
`origin/main` with green CI, it publishes every crate without `publish = false`, then tags and
pushes `vX.Y.Z`. The tag starts `.github/workflows/release.yml`, which creates the GitHub release
from that version's `CHANGELOG.md` section, with no assets. A rerun of `make release` skips crates
that are already published. Nothing here builds a binary: the `ironflowx` binary and its release
archives are [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow)'s (D85).

Run `make check` before rehearsing the release. In a fresh clone of the release candidate,
`make release-dry-run VERSION=X.Y.Z` verifies the unpacked crates via
`cargo publish --workspace --dry-run`. Cargo stages the packages locally in dependency order.
The rehearsal enables `ironflowx-proto/wire` and `ironflowx-doors/http` for those packages
when they are pending and runs with no `protoc` or `buf` on PATH. It prints the tag operations.
Live registry uploads and index visibility, tagging and GitHub release creation are publish steps.

| Job | Enforces | Run locally | When it fails |
|---|---|---|---|
| `fmt`, `clippy`, `clippy-macos`, `test` | Formatting, and comment lines of at most 100 columns in Rust and `ci/*.sh`, URLs exempt (`ci/comment-width.sh`: rustfmt does not wrap comments); lints with warnings denied, tests; `clippy` builds the workspace with neither `protoc` nor `buf` on `PATH` (SRV-14; `ci/no-protoc.sh`); `test` runs the event rules again with `arbitrary_precision`, the client's URL test again without `client-tls` and with both of `rustls`'s providers, and the crash test on Linux and macOS with `CRASH_KILLS=100` | `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `env -u CRASH_SEED CRASH_KILLS=100 cargo test --workspace`; event rules again with `serde_json`'s `arbitrary_precision` (D12): `cargo test -p ironflowx-events --features serde_json/arbitrary_precision`; the client's URL test without `client-tls`: `NO_CLIENT_TLS=1 cargo test -p ironflowx-proto --test client`; with both providers: `cargo test -p ironflowx-proto --test client --features client-tls,rustls/ring` | Fix the code |
| `deny` | Licences and advisories, Linux and macOS graphs (`deny.toml`) | `cargo deny check` | Replace the dependency, or extend `deny.toml` with a reason |
| `purity` | LED-15: pure crates' dependencies and calls; D17: only `ironflowx-cell` calls `SequencedTime::from_event_clock` (and one helper in each of `ironflowx-events`' and `ironflowx-execution`'s `tests/rules.rs`, which stands in for the ledger); D36: no crate but the credentials crate calls `SubmitAs::key` (`ci/no-key-attribution.sh` by name over the repository's Rust files, inside core, behind an off feature and in doc examples, prose aside, refusing a doc value it cannot read, D191: `ci/fixtures/key-attribution-in-docs` and `ci/fixtures/key-attribution-unreadable`, with `ci/fixtures/key-attribution-in-comment` it must pass), and no crate but the engine calls `Grant::submit_as` or, D165, `SubmitAs::engine` (`ci/fixtures/engine-attribution-outside-engine`; `ci/no-engine-attribution.sh` by name over the repository's Rust files, inside core, behind an off feature and in docs, refusing a doc value it cannot read, an included README or docs page among them); D191: the key, maker and engine-event checks refuse a `doc =` value they cannot read and an attribute a macro variable supplies (`ci/fixtures/attribution-forwarded-meta`, refused by each), and every check over `ci/ban-check` follows an `include!`, a `#[path]` or a loaded file's `mod` into a file its walk skips and refuses one it cannot load, a `mod` whose `#[path]` a macro may fill in among them (`ci/fixtures/attribution-included-file`, refused by all five), as "Source ban checks" says; RUN-14: no crate but `ironflowx-execution` calls `ironflowx_events::engine_event`, by name, alias or as a function value (in `ironflowx-events`, only its tests' one helper), and `ci/no-engine-event.sh` backs clippy up by name over every Rust and Markdown file outside those crates and the docs, doctests, `.rs` files it includes and code behind an off feature included, refusing an `include!` of another file (D191); TEN-4: no crate but the control plane calls the key digest's storage codec (`ci/no-digest-codec.sh` backs clippy up by name); every crate-wide ban in every `clippy.toml` and `.clippy.toml`, outside whole-line and trailing comments (`ci/clippy-bans.sh`); SRV-1: `ironflowx-doors`, and `ironflowx-proto` with the client, depend on no engine crate (`ci/no-engine-deps.sh`); SRV-2 and SRV-12: a proto the generator refuses fails its build, one package of `ci/fixtures/codegen` per refusal; `ci/red.sh`, which records a test check landing red, and `ci/must-reject.sh`; `ci/stable.sh`, which runs one test (of a test target, or with `--lib` of the library's unit tests) or tagged behaviors scenario 1000 times, twice the CPUs at once (`RUNS=`, `P=`), fails at the first failure and prints the PR's row (CODING_STANDARDS.md, "Interleavings are named"), against `ci/fixtures/stable`, whose `overlaps` shows the runs counted and at once, and whose `fails_on_the_seventh` fails on its seventh run and sleeps after it: the stop, at most 10 runs, is seen without timing, and the kill by a sleeper the seventh sees (`saw_sleeper`) before it fails, ending well under its 30 s; whose `src/lib.rs` holds a unit test `--lib` runs, beside a dependency's library it must not pick; whose `blocks_second_output` makes the second run's output file a directory, which exits 2, not 1; and a `wc` on `PATH` that fails or prints other than one count that fits, which exits 2, never stable; it is a local tool, not a job, since a load run on a shared runner measures the runner; `ci/survivors.sh`, which drops each `?` and `.map_err(..)?`, and each SQL `AND` conjunct, `ORDER BY` and argument of `MIN` or `MAX`, on the lines changed since `BASE`'s merge base (`origin/main` by default) or in the files named, runs a command on each mutant and prints each survivor's row for the PR, a mutant that does not compile (Cargo's `error[E` or `error: could not compile` in the output) counted unviable, a `WHERE`'s first or only conjunct left to a hand check (CODING_STANDARDS.md, "Test checks land red"), against `ci/fixtures/survivors`, whose 16 mutants survive, are killed or are unviable as its comments say, a `MAX` across lines and SQL `'..'` literals among them, beside a `#[cfg(test)]` module behind an attribute across lines with one nested in it, a test match arm and struct field, an out-of-line `#[cfg(test)] mod tests;`, a comment, a debug format, a `?Sized` bound and a macro's `$(,)?` it must not mutate; a temporary git repository whose unchanged line, file outside `crates/*/src` and path git quotes it must not mutate, and whose non-ASCII path it must; a file named `-n.rs`; a command with no mutant failing, which exits 2; and a HUP, a TERM, a file the command makes a directory, a link or edits, another file it edits, and a `cp` on `PATH` that fails the restore, each leaving the file as the run found it or keeping its copy, named, and exiting 2; a local tool before review, not a job, like `ci/stable.sh` (D129); `ci/app-ref.sh`, which reads the app branch `conformance` tests (D122), one fixture of `ci/fixtures/app-ref` per refusal and one branch it must read; OPR-9: `ExecutionService`'s descriptor is byte for byte foundation's at `v0.5.0`: `execution.proto`'s file descriptor, its service, methods, their options and its messages, and every message and enum of another file they reach, with the name, package, options and syntax of its file, and every extension a file declares (the custom options), compiled without source info, so a comment does not count, but for the additions the 0.6 PRD's "Amends" table lists, each pinned as and where it is, a field last in its message with the oneof it brings, the oneofs after it renumbered as they were, any of them absent but a field in a oneof another addition brings, or one whose synthetic oneof's index follows a oneof another addition brings (`timeout_seconds` after `sleep`), which comes only with that one (`ADDED` and `NEW` in `ci/descriptor-check`; each 0.6 ticket adds the ones it lands) (`ci/execution-descriptor.sh`, which fetches the tag when the clone lacks it, over `ci/descriptor-check`); with no argument it checks the set `ironflowx-proto` exports (`wire::FILE_DESCRIPTOR_SET`), what executors are served; its fixtures are today's proto files with one edit each, made by `ci/purity.sh` in a temporary root searched first, one per way to change the descriptor, a type moved to another file among them, an addition the PRD does not list, in a listed oneof, after a listed field, in a listed oneof of the answer and as a message, and a listed one renumbered, retyped, out of its oneof or changed, `timeout_seconds` without `sleep` among them, and a comment, a field nothing reaches, a new option and 0.5's shape without the additions it must pass; `ci/fixtures/execution-descriptor`'s `timestamp.proto`, as proto3 it must pass and as proto2 it must not; and three defective exports served in the exported set's place (`DESCRIPTOR_CHECK_EXPORTED`), which it must reject: the set without its custom options; without an import's file, with `execution.proto` twice, with `Event` declared in two files, and with `options.proto`'s import of `descriptor.proto` dropped, each a set a descriptor pool refuses (`prost-reflect`'s, as an executor's would); and with options on `content_type`'s synthetic oneof, which `v0.5.0` has without; TMR-11: every field and extension of every message of every `.proto` file under `crates/ironflowx-proto/proto`, `ExecutionService`'s or not, imported or not, is listed as it is in the committed `ci/descriptor-check/fields.txt`, one line each with its message (an extension's, the one it extends), number, name, label, type (a named type with its kind, `message`, `enum`, or `map` for a map's entry), JSON name quoted, oneof, proto3 `optional`, whether it has presence (a proto2 singular field has, as a proto3 `optional` has) and whether it is an extension, and every field of `v0.5.0`'s is there as it was (`ci/proto-fields.sh`, over `ci/descriptor-check`, which fetches the tag as OPR-9's does; with no argument that directory, with roots every `.proto` file under them, files the compiler supplies, the well-known types, aside; `--write` writes the file whole beside it and renames it over it, so a write that fails leaves it as it was, and only adds: it refuses when a line already there is gone or changed, so a listed field, 0.6's among them, is pinned, and only a hand edit of the file changes one; run one `--write` at a time: two at once on one checkout can drop a line one of them adds, still uncommitted, and the check then refuses the file while the proto has that field): a field added fails until the file lists it, so it is a visible diff, a listed field changed fails, and a field of `v0.5.0` renumbered, retyped or removed fails even with the file written from it; field lines not as `--write` writes them, a line twice or two out of order, fail (comments may differ); a file of editions is refused; its fixtures, made as OPR-9's are, renumber, retype, remove, rename and make implicit `Run.deadline`, which `ExecutionService` does not reach, change a `v0.5.0` field's label and JSON name, give a field a JSON name that spells the rest of a line, add a field, a nested one, one in a file nothing imports and one in a file under `google/`, each refused against the file; renumber `Run.deadline` under `--write`, refused and the file left as it was; turn `Environment` proto2, which gives its singular fields presence, refused against the file and `v0.5.0`; leave a write past a file size limit with the file as it was; turn a message-typed field's type into an enum of the same name, a map into a list of its entry message, and extend a message of ours at file and at message scope, each refused against a file written without it; and renumber `Run.lost_leases`, a `v0.5.0` field, with the file written from it, which only the `v0.5.0` comparison refuses; a comment passes; it lists fields only, not enum values, services or field options, which OPR-9 compares for what executors read; crash test: no published crate (Cargo's `publish` is not `false`, set or inherited) can build with `__fault-points`: by default, through a dependency or a feature of its own, on any target; the one route allowed is a crate's own `__fault-points` forwarding to a dependency's; a dev-dependency, which does not ship, does not count (D23; `ci/no-fault-points.sh`, which needs `jq`); the archive `cargo package` makes of every published workspace member holds a `LICENSE` at its root with the root `LICENSE`'s text, one crate of `ci/fixtures/crate-licenses` per way to miss it (`ci/crate-licenses.sh`, which needs `jq`) | `ci/purity.sh` | See [Pure crates](#pure-crates); for an engine crate, call it through `Operations`; for the generator, say what the proto leaves out; for `__fault-points`, drop it from the published crate's defaults or dependency; for the licence, copy the root `LICENSE` into the crate's directory; for the execution descriptor, leave what an executor sends and reads as `v0.5.0` has it, but for an addition the PRD lists, pinned in `ci/descriptor-check`, or ask the maintainer: OPR-9 is a promise to every executor; for the proto's fields, run `ci/proto-fields.sh --write` and commit `ci/descriptor-check/fields.txt` with a field you mean to add, and leave a listed field, `v0.5.0`'s or 0.6's, as it was: a published client decodes by number; a listed line changes only by hand, with the maintainer's word |
| `wasm` | A pure crate builds for WASM: `cargo check --target wasm32-unknown-unknown` of `ironflowx-core`, `ironflowx-events`, `ironflowx-authz` and `ironflowx-execution`, one crate a run, so no other crate's features build it. A dependency or a cfg without wasm support fails it; threads, the clock and the filesystem still compile there, so `purity`'s bans keep them out | `rustup target add wasm32-unknown-unknown`, then `cargo check --locked --target wasm32-unknown-unknown -p <crate>` for each | Replace the dependency or the code that has no wasm support |
| `conformance` | [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow)'s suite, its binary, CLI, behaviors and server crash test included, against this checkout, on Linux and macOS: the job checks out the branch `ci/app-ref` names, as `refs/heads/<branch>` so no tag of that name can stand in, `main` unless a PR changes it (D122; see [A change the app must follow](#a-change-the-app-must-follow)), and runs its `ci/conformance.sh`, which points every foundation crate it uses at this checkout through a `[patch]` and runs the app's suite with the test helpers under its `vendor/foundation` copied from this checkout and the feature files at the app's pin (D128). A change here that breaks the app fails before it merges. A PR that changes only `docs/` and Markdown files passes it without running the suite: its steps are skipped, not the job, which would then pass every PR. A malformed `ci/app-ref` fails it, naming the file (`ci/app-ref.sh`; `ci/purity.sh` runs its fixtures, in `ci/fixtures/app-ref`) | `ci/check.sh` fetches the same `refs/heads/<branch>` into a temporary directory and runs `ci/conformance.sh .`; by hand, `<ironflow>/ci/conformance.sh <this checkout>` | Fix the change, or, for a change the app must follow, land it as a pair: see [A change the app must follow](#a-change-the-app-must-follow) |
| `embed` | Standalone examples outside the workspace, on Linux and macOS: `examples/embed` (the PRD's last "Done when", on `ironflowx` and `tokio` only, with `.cargo/config.toml` patching `ironflowx` to this checkout; delete that file and `Cargo.lock` there to build the published release; its `executor` binary runs the reference executor loop's scenarios, and `tests/executor.rs` runs each as a test for `ci/stable.sh`, D189) and `examples/coffee-shop` (visual runs example over `ironflowx-host` and `ironflowx::proto::Client`) | `cd examples/embed && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo run --locked && cargo run --locked --bin executor`, then `cd examples/coffee-shop && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked` | Fix the facade, host or example; a new dependency of an example also needs `cargo update` there |
| `public-api` | D21: each crate's public API matches `public-api/<crate>.txt`, `ironflowx-proto`'s with `client` and without `wire` and `server`; LED-9: nothing public takes a bare `EnvironmentId`; no public API names a dependency's type, but the `axum::Router` the door returns and the host helper takes; `ci/api-rules.sh`: nothing turns an `Address` into an ID (TEN-8), `KeyDigest` exposes nothing but `ct_eq` and its codec (TEN-4); `ci/no-secret-in-errors.sh`, over rustdoc's JSON, private and hidden items included: no error type holds a `Secret`, or is used with one (TEN-3); each `compile_fail` doctest names an error code (`ci/compile-fail-codes.sh`) and fails with it, which only nightly rustdoc checks | `ci/public-api.sh` | Review the printed diff, then `ci/public-api.sh --bless` and commit the snapshot; a new `pub use` line of ours in a snapshot also needs its name in `ci/no-dependency-types.sh` |
| `doc-pins` | D16: docs name only the `segment-log-core` version `crates/ironflowx-cell/Cargo.toml` pins (tag-pinned links); D183: the published crates are exactly those `ci/published` lists, one name a line, the list `ci/public-api.sh` snapshots, so the facade cannot drop out unseen, each at the workspace version, `[workspace.package]`'s, which carries no build metadata and is also the first `version = "x.y.z"` line, as `ci/release.sh` reads it; every requirement on a workspace crate names exactly that version (`x.y.z`, `^x.y.z` or `=x.y.z`): each `[workspace.dependencies]` entry, used or not, the root's and each example workspace's, and each dependency of the workspace's packages and of every package under `examples/` (links followed, `target` skipped), but a path-only one of an unpublished package or of a published crate on itself as a dev-dependency, and a git one of an unpublished package's dev-dependency (none since D187, which moved the `v0.5.0` client to `ci/client-05`, outside the workspace); a path dependency that writes a wildcard (`*`, `x` or `X`) is not path-only, so the manifests are read for it; a `[workspace.dependencies]` requirement is compared without the ASCII spaces around each comparator and after its operator and without each comparator's well-formed build metadata, as Cargo reads it, so a tab, a newline or a non-breaking space stays a finding; and `CHANGELOG.md`'s first `## <digit>` heading is `## <version> - <title>`, the title starting with a non-blank, the section the release reads, in D183's form (`ci/check-versions.sh`, which needs `jq` and Python 3.11 or later for `tomllib`, and stops when a tool it runs fails or Cargo cannot read a manifest; `tomllib` reads TOML 1.0, so it refuses a manifest only TOML 1.1 allows, a multi-line inline table, which Cargo takes). Its fixtures: `ci/fixtures/stale-version`, which it must reject: a `version` line before `[workspace.package]`, a crate at another version, a published crate the list lacks, a listed one that is not published, one listed twice and a line that is not a name, a stale used entry and eight unused ones, one indented with a quoted key, one whose build metadata comes before a second comparator, one with an empty build metadata, one with a tab after its operator, one with a space inside its version, one with a second build metadata, one with a tab after its version, an inherited requirement, a published crate's path-only and git dependency and dev-dependency, a path dependency of a published and of an unpublished crate that writes `*`, one that writes `x` and one that writes `X`, an example whose own workspace requires `*`, a stale example, a linked one and a nested one by git, and a bare older newest release; `ci/fixtures/versions-unset`, with no workspace version; `ci/fixtures/versions-bare-heading`, `ci/fixtures/versions-blank-title` and `ci/fixtures/versions-dash-only`, whose newest release is the workspace version with no title, with a dash and blanks for one and with a dash alone, and whose lists hold only a comment; `ci/fixtures/versions-build-metadata`, whose workspace version has build metadata; and `ci/fixtures/versions-ok`, which it must pass: `0.6.0`, `=0.6.0` and `= 0.6.0+build`, a published crate with an upper-case name, an indented unused entry with a quoted key, a path-only self dev-dependency, an unpublished crate at its own version by path alone, with a git dev-dependency on an older release, an example by registry, and an Unreleased section | `ci/doc-pins.sh` | Re-pin the printed links to the new tag, or drop the version from the line; for a version, bump `[workspace.package]` and `[workspace.dependencies]` together, and the examples' requirements, then refresh each lockfile (`cargo metadata` in its directory) |
| `maintainer-only` | No outside contributions: a PR must come from a branch of this repository, which only those with write access, and Dependabot, can push. A push to `main` passes it | None: it reads the pull request | Close the PR; a maintainer opens the change from a branch here |
| `soak` | The crash test's longer soak before publishing: `inputs.kills` seeded kills (10000 by default) on Linux and macOS. Runs only when started by hand, with every other job, and is not required | `gh workflow run ci --ref <branch> -f kills=10000`; on your machine, `env -u CRASH_SEED CRASH_KILLS=10000 cargo test -p ironflowx-crash-test --locked --test crash seeded_random_kills`. The server crash soak, of the binary, is [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow)'s | Replay the printed `CRASH_SEED=<seed> CRASH_KILLS=1` and fix the ledger, the open or the key change it fails in |
| `lint-ci` | actionlint and shellcheck over the workflow, `ci/*.sh` and `.githooks/*`; the `main` ruleset requires exactly the jobs of `ci.yml` but `soak` (`ci/required-checks.sh`, which reads the live ruleset) | `actionlint && shellcheck -x ci/*.sh .githooks/* && ci/required-checks.sh` | Fix the script; for a job, add it to the ruleset's required checks, or remove it there |

The `clippy`, `clippy-macos`, `test`, `wasm`, `conformance`, `embed` and `public-api` jobs
restore a build cache (`Swatinem/rust-cache`). Only a push to `main` saves one, so PRs do not
evict each other from the repository's cache quota. A stale cache only slows a build: Cargo
rebuilds what changed.

The existing test job runs 8 seeded execution histories per platform, and `soak` runs 128.
See [Execution model](../docs/invariants.md#execution-model) for the replay command.

The `test` job also builds and tests the facade in three separate Cargo invocations, with its
default features, with `client`, and with `client-tls`. Each asserts exactly which facade features
are on. Both client builds compile the `whoami` example and check the schemes the client accepts.
Separate invocations keep the rest of the workspace from switching the proto client's features on.
`ci/no-facade-http.sh` also checks the default facade dependency graph for the HTTP and TLS
packages used by the proto client. The facade with `client-tls` enabled supplies its rejecting
fixture.

## Adding an operation

1. Add the RPC and messages to the wire proto. Update the wire exports and domain conversions.
   Mark reads with `idempotency_level = NO_SIDE_EFFECTS`.
2. Define the domain request and answer and the `Operations` method. Implement the method
   on the engine and the proto client.
3. Add one row to the service in `for_each_operation!` (D136). Name the domain and wire
   requests and answers, required scope and effect. The table supplies the RPC name and the
   signatures used by the HTTP door, host `Logged` and the test adapters.
4. Extend the independent scope expectations and operation-specific test fixtures. Review
   and bless the public API snapshot, and follow the app-pair steps below.

## A change the app must follow

A foundation PR fails `conformance` against the app's `main`, and the app cannot change first,
when:

- it adds an operation, a scope or an error kind:
  [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow) implements `Operations` itself and
  lists the operations in its scenarios;
- it changes a signature the app calls, or adds a field to a type the app's own code or tests
  build or destructure in full: `OpError`,
  `Opened`, `EmitRequest`, `EmitBatchRequest`, `CreateKeyRequest`, `RevokeKeyRequest`,
  `GetEventRequest`, `ListEventsRequest`, `ListKeysRequest`, `Event`, `EventPage`,
  `WhoamiRequest`, `ListEnvironmentsRequest`, `PutFunctionRequest`, `StartRunRequest`,
  `GetRunRequest`, `ClaimRunRequest`, `HeartbeatRequest`, `ExplainRunRequest`, `Bootstrap` and
  `KeyParts`, as of 0.5;
- it removes or moves a vendored helper file (`vendor/foundation` there), or changes a helper so
  that a name or value the app's tests use is removed, renamed or changed, or so that the helper
  needs a dependency the app's tests lack, or a file the app does not vendor (a module a helper
  declares with `#[path]`, as `runs.rs` does `sleep.rs` from 0.6).

A version bump is not one: the app's `ci/conformance.sh` takes the checkout's version into its
lock and refuses a run that would test the pin (D183).

A field added to a type only the vendored helpers build is not one: `conformance` compiles the
helpers from this checkout (D128).

When one of the three triggers above applies, the change lands as a pair (D122):

1. The app's change goes on a branch of `ironflowx/ironflow`, pinned to the foundation PR's head
   commit.
2. The foundation PR replaces the one line of `ci/app-ref`, `main`, with that branch's name, so
   `conformance` builds and runs the app at that branch against the PR.
3. The foundation PR merges. The app's branch moves its pin to the merge commit and merges to the
   app's `main`. The app deletes a branch when its PR merges, so restore it at once (the PR's
   "Restore branch"): `main` names it, and its checkout fails while it is gone.
4. The next foundation PR sets `ci/app-ref` back to `main`. The app's branch is kept until it has:
   until then, `main` and every PR that runs the suite test the app at that branch.

A foundation PR that breaks nothing in the app leaves the file alone. The file holds one line, a
branch name, and nothing else: a missing file, an empty one, more than one line, a byte other than
an ASCII letter, a digit, `.`, `_`, `-` or `/` (a trailing space, a CR, a BOM), or a name git
refuses for a branch (`git check-ref-format --branch`) fails `conformance` with a message that names
the file. A name git takes with another byte, `+`, `@` or a non-ASCII letter, is refused too: name
the app's branch without them. A well-formed name of no branch, a typo or `origin/<branch>`, fails
at the checkout, whose message names the ref but not the file (without an exact match, Git can expand
`refs/heads/<name>` to one of: `refs/refs/heads/<name>`, a tag or a branch
literally named so, `refs/remotes/refs/heads/<name>`, or that last with `/HEAD`; the app has none).
A commit or a tag cannot be named.

## Pure crates

`ironflowx-core`, `ironflowx-events`, `ironflowx-authz` and `ironflowx-execution` are pure
(LED-15). Each has:

- `ci/purity/<crate>.allow`: every crate it may depend on, transitively, with all its features on,
  on this machine's target and on wasm32. A new dependency of a pure crate goes here, with each
  crate it pulls in; `ci/check-deps.sh` prints what is missing.
- `clippy.toml`: core's file bans the clock, filesystem, network, threads, the environment,
  arguments, the process and parent process IDs, threads' handles and IDs, the available
  parallelism, OS randomness and `HashMap`; events links to it; authz copies it less the
  `SubmitAs::key` ban, and
  execution less the `engine_event` ban, since execution rules make the engine's events
  (`ci/clippy-bans.sh` checks each copy). A pure crate uses `BTreeMap`.
- The `#![forbid(...)]` header at the top of `src/lib.rs`, so an inner `#[allow]` cannot lift a ban.

A new pure crate needs all three, plus a `ci/check-deps.sh` line in `ci/purity.sh` and its name in the `wasm` job's list, in `ci.yml` and `ci/check.sh`. A new crate of
any kind needs its name in `ci/published` if published, or else in `ci/public-api.sh`'s loop, and a
blessed snapshot; a published one, a copy of the root `LICENSE` in its directory.

## Fixtures

Some crates in `fixtures/` build against the workspace's crates from outside the workspace, so
`cargo` there does not show them breaking. After changing a public type or function, grep
`fixtures/` for it: `must-reject.sh` rejects a fixture that fails for a compile error instead of
its lint. Each of its patterns must be in exactly one line of the output, its own: where one name
starts another, write enough of the line to tell them apart.

`client-05/` is the 0.5 release's `Client`, built from the `v0.5.0` tag with a lock of its own.
`crates/ironflowx-behaviors/tests/run_timeouts.rs` serves an engine and runs it, so TMR-8's check
of what 0.5 decodes runs in a process of its own: the 0.5 release pins `serde_json` exactly, to
another version than the workspace's, and one graph holds one (D187). The test builds it on every
run, under its test target's `tmp/client-05`, or runs the one `IRONFLOWX_CLIENT_05` names, an
absolute path, which the caller builds and keeps current. To run it many times, build it and take
the path Cargo reports, wherever `CARGO_TARGET_DIR` puts it, in Bash from the repository's root
(`jq`); a failed build stops it before the runs:

```bash
set -o pipefail
client=$(cargo build --locked --message-format=json \
  --manifest-path ci/client-05/Cargo.toml | jq -r 'select(.executable) | .executable') &&
  [ -n "$client" ] && export IRONFLOWX_CLIENT_05="$client" &&
  ci/stable.sh ironflowx-behaviors run_timeouts --exact a_05_client_reads_fired_entries
```

Runs that build it themselves share its path under a lock held until the client starts. On
Windows, which foundation's CI does not run, a second run's build could fail to replace the
executable while the first one's client still runs. An
offline run fetches its dependencies first, with `cargo fetch --manifest-path
ci/client-05/Cargo.toml`, since an outer `--offline` does not reach that build. It is in no job's
graph of its own, `deny` included: it ships nothing.

## Tools

`ci/tools.env` pins every tool version; CI reads it, and `ci/install-tools.sh` installs the nightly,
cargo-public-api and cargo-deny locally at those pins. `jq`, which `ci/no-fault-points.sh` and
`ci/crate-licenses.sh` need, is not pinned: it comes with the GitHub runners and macOS. So do
`ruby`, which `ci/no-secret-in-errors.sh` and `ci/required-checks.sh` need, and, on the runners,
`gh`, which the latter needs. `ci/check-versions.sh` needs Python 3.11 or later, for `tomllib`: the runners have it, but
macOS's own `python3` is older, so install one (Homebrew's, or a version manager's) first on `PATH`.
