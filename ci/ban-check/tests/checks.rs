use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::{fs, process::Command};

/// Every spawn here holds this lock, and a test that opens a descriptor its child must not share
/// holds it from opening it until its child exits: a child another test forks meanwhile inherits
/// the descriptor until it execs, keeping a pipe's reader alive or a copied binary busy.
static SPAWN: Mutex<()> = Mutex::new(());

fn spawning() -> MutexGuard<'static, ()> {
    SPAWN.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn counts_tokens_in_the_exempt_file() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("crates/ironflowx-events/tests");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("rules.rs");
    for (source, expected) in [
        ("// from_event_clock\n\"from_event_clock\"", 0),
        ("from_event_clock_backup(); from_event_clock()", 0),
        ("from_event_clock(); r#from_event_clock()", 1),
    ] {
        fs::write(&file, source).unwrap();
        let _spawn = spawning();
        let result = Command::new(env!("CARGO_BIN_EXE_ban-check"))
            .current_dir(root.path())
            .args(["event-clock", "crates"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(expected), "{result:?}");
        if expected == 1 {
            assert!(String::from_utf8(result.stdout).unwrap().contains("2 uses"));
        }
    }
}

#[test]
fn reports_rust_examples_at_their_source_lines() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source, lines) in [
        (
            "doc.rs",
            "/// mentions engine_event\n/// ```ignore\n/// # engine_event();\n/// ```\n#[doc = r#\"\n```rust\nengine_event();\n```\n\"#]\nfn documented() {}",
            vec![3, 7],
        ),
        (
            "attributes.rs",
            r###"#[doc = "```rust"]
#[allow(dead_code)]
#[doc = "engine_event();"]
#[doc = "```"]
fn example() {}
#[cfg_attr(docsrs, doc = r#"```rust
engine_event();
```"#)]
fn conditional() {}"###,
            vec![3, 7],
        ),
        (
            "classes.md",
            "```rust,{.example}\nengine_event()\n```\n```ignore (external setup)\nengine_event()\n```\n```custom,{.rust}\nengine_event()\n```",
            vec![2, 5],
        ),
        (
            "doc.md",
            "engine_event\n\n```text\nengine_event\n```\n\n```\nengine_event();\n```",
            vec![8],
        ),
    ] {
        fs::write(dir.path().join(file), source).unwrap();
        let _spawn = spawning();
        let out = Command::new(env!("CARGO_BIN_EXE_ban-check"))
            .current_dir(dir.path())
            .args(["engine-event", file])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let expected: String = lines
            .iter()
            .map(|n| format!("{file}:{n}: {}\n", source.lines().nth(n - 1).unwrap()))
            .collect();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    }
}

#[test]
fn multiline_string_is_never_a_clippy_ban() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("crates")).unwrap();
    let config = include_str!("../../../clippy.toml").replace(
        "path = \"ironflowx_events::engine_event\"",
        "path = \"unrelated\"",
    );
    fs::write(
        dir.path().join("clippy.toml"),
        format!("{config}\nnotes = '''\n{{ path = \"ironflowx_events::engine_event\" }}\n'''\n"),
    )
    .unwrap();
    let _spawn = spawning();
    let out = Command::new(env!("CARGO_BIN_EXE_ban-check"))
        .current_dir(dir.path())
        .args(["clippy", "."])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "./clippy.toml: missing the ironflowx_events::engine_event ban"
    );
}

fn check(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    let _spawn = spawning();
    Command::new(env!("CARGO_BIN_EXE_ban-check"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn incomplete_scan_takes_precedence_over_a_violation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.rs"), "engine_event()").unwrap();
    let input = dir.path().join("b.rs");
    fs::create_dir(&input).unwrap();
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("b.rs: expected a readable regular file")
    );
    fs::remove_dir(&input).unwrap();
    fs::write(&input, "").unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o000)).unwrap();
    // Root can read mode 000. Run the checker as an unprivileged reader in that case, from a
    // copy no other test's child holds open.
    let _spawn = spawning();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ban-check"));
    if fs::File::open(&input).is_ok() {
        use std::os::unix::process::CommandExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_ban-check"), dir.path().join("check")).unwrap();
        cmd = Command::new(dir.path().join("check"));
        cmd.uid(65534);
    }
    let out = cmd
        .current_dir(dir.path())
        .args(["engine-event", "."])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("b.rs: Permission denied")
    );
}

#[test]
fn dangling_config_fails_even_when_root_is_valid() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("clippy.toml"),
        include_str!("../../../clippy.toml"),
    )
    .unwrap();
    let crate_dir = dir.path().join("crates/ironflowx-events");
    fs::create_dir_all(&crate_dir).unwrap();
    std::os::unix::fs::symlink("missing", crate_dir.join(".clippy.toml")).unwrap();
    let out = check(dir.path(), &["clippy", "."]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("ironflowx-events/.clippy.toml")
    );
}

#[test]
fn key_check_matches_tokens_across_comments_and_doc_examples() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("who.rs"), "/// ```\n/// Self::key()\n/// ```\nSelf:: /* nested /* : */ */ r#key();\nSelf::keyhole();\nlet _ = r##\"Self::key\"##;").unwrap();
    let out = check(dir.path(), &["key-attribution", "who.rs"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "who.rs:2: /// Self::key()\nwho.rs:4: Self:: /* nested /* : */ */ r#key();\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn full_disk_fails_the_check() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("test.rs"), "engine_event()").unwrap();
    let _spawn = spawning();
    let out = Command::new(env!("CARGO_BIN_EXE_ban-check"))
        .current_dir(dir.path())
        .args(["engine-event", "test.rs"])
        .stdout(fs::File::options().write(true).open("/dev/full").unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("No space left on device")
    );
}

#[test]
fn broken_output_pipe_fails_the_check() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("test.rs"), "engine_event()").unwrap();
    let _spawn = spawning();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_ban-check"))
        .current_dir(dir.path())
        .args(["engine-event", "test.rs"])
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("Broken pipe")
    );
}

#[test]
fn clippy_copies_preserve_all_settings_and_ban_multiplicities() {
    let dir = tempfile::tempdir().unwrap();
    let root = include_str!("../../../clippy.toml");
    fs::write(dir.path().join("clippy.toml"), root).unwrap();
    let core = dir.path().join("crates/ironflowx-core");
    let copy = dir.path().join("crates/ironflowx-execution");
    fs::create_dir_all(&core).unwrap();
    fs::create_dir_all(&copy).unwrap();
    fs::write(core.join("clippy.toml"), format!("{root}\nmsrv = '1.100'")).unwrap();
    let mut entries: Vec<_> = root
        .lines()
        .filter(|s| s.trim().starts_with('{') && !s.contains("ironflowx_events::engine_event"))
        .collect();
    entries.reverse();
    let valid = format!(
        "msrv = '1.100'\ndisallowed-methods = [\n{}\n] # copy",
        entries.join("\n")
    );
    for (config, code) in [
        (valid.clone(), 0),
        (valid.replace("1.100", "1.99"), 1),
        (valid.replace("only ironflowx-cell", "only the ledger"), 1),
        (
            valid.replace(entries[0], &format!("{}\n{}", entries[0], entries[0])),
            1,
        ),
    ] {
        fs::write(copy.join("clippy.toml"), config).unwrap();
        let out = check(dir.path(), &["clippy", "."]);
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        if code == 1 {
            assert!(
                String::from_utf8(out.stdout)
                    .unwrap()
                    .contains("its bans differ")
            );
        }
    }
}

#[test]
fn doc_reading_rules_refuse_a_doc_value_they_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    // Past ten cfg_attr predicates, an item's docs are more texts than the check reads; one
    // predicate holds or not for all the fragments it guards.
    let guarded = |n: usize| -> String {
        (0..n)
            .map(|i| format!("#[cfg_attr(f{i}, doc = \"x\")]\n"))
            .collect()
    };
    let source = format!(
        "/// Keys are attributed with [`SubmitAs::key`].\n#[doc = include_str!(\"guide.md\")]\nfn a() {{}}\n#[cfg_attr(docsrs, doc = concat!(\"x\"))]\nfn b() {{}}\n#[doc = \"read\"]\nfn c() {{}}\n{}fn d() {{}}\n{}{}fn e() {{}}\n",
        guarded(11),
        guarded(10),
        "#[cfg_attr(f0, doc = \"x\")]\n".repeat(5),
    );
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "lib.rs:2: a doc value this check cannot read, so it refuses it: #[doc = include_str!(\"guide.md\")]\n\
             lib.rs:4: a doc value this check cannot read, so it refuses it: #[cfg_attr(docsrs, doc = concat!(\"x\"))]\n\
             lib.rs:8: a doc value this check cannot read, so it refuses it: #[cfg_attr(f0, doc = \"x\")]\n",
            "{rule}"
        );
    }
    // A fragment cleaning leaves no line is still refused at its attribute.
    let source = format!(
        "#[cfg_attr(p0, doc = \"\\n\")]\n{}pub fn f() {{}}\n",
        (1..11)
            .map(|i| format!("#[cfg_attr(p{i}, doc = \"x\")]\n"))
            .collect::<String>()
    );
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let out = check(dir.path(), &["key-attribution", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "lib.rs:1: a doc value this check cannot read, so it refuses it: #[cfg_attr(p0, doc = \"\\n\")]\n"
    );
    // An attribute over several lines is refused at its first.
    let source = format!(
        "#[cfg_attr(\n    p0,\n    doc =\n    \"x\"\n)]\n{}pub fn f() {{}}\n",
        (1..11)
            .map(|i| format!("#[cfg_attr(p{i}, doc = \"x\")]\n"))
            .collect::<String>()
    );
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let out = check(dir.path(), &["key-attribution", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "lib.rs:1: a doc value this check cannot read, so it refuses it: #[cfg_attr(\n"
    );
}

#[test]
fn every_rule_refuses_an_include_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"#[cfg(feature = "optional")]
include!("cases.inc");
include!("cases.rs.in");
include!("cases.rs");
include!(concat!(env!("OUT_DIR"), "/wire.rs"));
include!(concat!(env!("OUT_DIR"), "/wire.inc"));
std::include! { "nested/cases.rs" }
core::include!["cases.txt"];
macro_rules! cases { ($file:expr) => { include!($file); }; }
let _ = "include!(\"cases.inc\")"; // include!("cases.inc")
include!(concat!(env!("HOME"), "/wire.rs"));
fn include() {}
r#include!("cases.inc");
macro_rules! tokens { ($($t:tt)*) => { include! $($t)* }; }
include!(concat!(env!("OUT_DIR"), "/wire.rs"]);
include!("hidden/.rs");
include!("missing.rs");
use std::include as inc;
use core::{include as other};
include!("cases.rs",);
let _ = include as u8;
#[must_use = include!("reason.inc")]
include!["cases.rs"];
#[must_use = r#include!("reason.inc")]
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    // The walk reads `cases.rs` and `nested/cases.rs`, not `hidden/.rs`, which has no extension.
    for file in ["cases.rs", "nested/cases.rs", "hidden/.rs"] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "fn included() {}\n").unwrap();
    }
    let refused = [2, 3, 6, 8, 9, 11, 13, 14, 15, 16, 17, 18, 19, 22, 24];
    for rule in [
        "event-clock",
        "key-attribution",
        "digest-codec",
        "engine-event",
        "engine-attribution",
    ] {
        let out = check(dir.path(), &[rule, "."]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        let expected: String = refused
            .iter()
            .map(|n| {
                format!(
                    "./lib.rs:{n}: an include! this check cannot read, so it refuses it: {}\n",
                    source.lines().nth(n - 1).unwrap()
                )
            })
            .collect();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
}

#[test]
fn doc_reading_rules_refuse_an_attribute_a_macro_fills_in() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"macro_rules! documented { ($meta:meta) => { #[$meta] pub fn guided() {} }; }
documented!(doc = include_str!("../guide.md"));
macro_rules! inner { ($m:meta) => { mod m { #![ $m ] } }; }
macro_rules! forwarded { ($(#[$attr:meta])*) => { $(#[cfg_attr(all(), $attr)])* fn f() {} }; }
#[cfg(test)]
#[then(regex = r"^it has version (\d+)$")]
fn plain() {}
macro_rules! nested { ($m:meta) => { #[cfg_attr(all(), x = [0], $m)] fn n() {} }; }
macro_rules! supplied { ($attr:tt) => { # $attr fn s() {} }; }
macro_rules! lone { ($n:ident) => { # (); let $n = [0]; }; }
macro_rules! harmless { ($f:literal, $n:literal) => { #[cfg(feature = $f)] #[serde(rename = $n)] #[cfg_attr($p, allow(dead_code))] #[cfg_attr(all(), cfg(any(feature = "a", $f)))] fn x() {} }; }
macro_rules! twice { ($m:meta) => { #[cfg_attr(all(), cfg_attr(all(), $m))] fn t() {} }; }
macro_rules! named { ($n:ident) => { #[$n = "x"] fn n() {} }; }
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let message = |n: usize| {
        format!(
            "lib.rs:{n}: an attribute a macro fills in, which this check cannot read, so it refuses it: {}\n",
            source.lines().nth(n - 1).unwrap()
        )
    };
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        let expected = [1, 3, 4, 8, 9, 12, 13].map(message).concat();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
    for rule in ["event-clock", "digest-codec"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(0), "{rule}: {out:?}");
    }
}

#[test]
fn doc_reading_rules_refuse_each_item_head_a_macro_variable_opens() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"extern crate self as api;
#[macro_export]
macro_rules! ty { () => { W } }
pub struct W;
macro_rules! make { ($a:tt, $b:tt) => {
/// First.
$a ::api::ty!() {}
/// Second.
$b ::api::ty!() {}
}; }
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let message = |n: usize| {
        format!(
            "lib.rs:{n}: docs whose item a macro hides, which this check cannot read, so it refuses it: {}\n",
            source.lines().nth(n - 1).unwrap()
        )
    };
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        let expected = [7, 9].map(message).concat();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
    for rule in ["event-clock", "digest-codec"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(0), "{rule}: {out:?}");
    }
}

#[test]
fn markdown_prose_may_name_an_include_or_a_forwarded_attribute() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("guide.md"),
        "A macro may write `#[$meta]`, and a test file `include!(\"cases.inc\")`.\n",
    )
    .unwrap();
    let out = check(dir.path(), &["engine-event", "guide.md"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

#[test]
fn a_file_the_walk_skips_is_checked_where_it_is_included() {
    let dir = tempfile::tempdir().unwrap();
    let doors = dir.path().join("crates/ironflowx-doors");
    for (file, source) in [
        (
            "crates/ironflowx-authz/src/helpers.rs",
            "fn h(id: KeyId) { SubmitAs::key(id); }\n",
        ),
        ("crates/ironflowx-authz/src/clean.rs", "fn c() {}\n"),
        (
            "crates/ironflowx-doors/target/gen.rs",
            "fn g(id: KeyId) { SubmitAs::key(id); }\n",
        ),
        ("crates/ironflowx-doors/src/sibling.rs", "fn s() {}\n"),
        (
            "crates/ironflowx-authz/src/paths.rs",
            "fn p(id: KeyId) { SubmitAs::key(id); }\n",
        ),
        ("crates/ironflowx-doors/.git/helper.rs", "fn clean() {}\n"),
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let source = "#[cfg(feature = \"off\")]\ninclude!(\"../../ironflowx-authz/src/helpers.rs\");\ninclude!(\"../target/gen.rs\");\ninclude!(\"sibling.rs\");\n#[path = \"../../ironflowx-authz/src/clean.rs\"]\nmod clean;\n#[path = \"../../ironflowx-authz/src/paths.rs\"]\nmod again;\ninclude!(\"../../ironflowx-authz/src/folder.rs\");\n#[path = \"../.git/helper.rs\"]\nmod git;\n";
    fs::write(doors.join("src/lib.rs"), source).unwrap();
    // A directory the walk skips, named as a Rust file.
    fs::create_dir(dir.path().join("crates/ironflowx-authz/src/folder.rs")).unwrap();
    let out = check(dir.path(), &["key-attribution", "crates"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    // The exempt crate's file is checked once, under the rule of the crate that compiles it.
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "crates/ironflowx-doors/src/lib.rs:3: an include! this check cannot read, so it refuses it: include!(\"../target/gen.rs\");\n\
         crates/ironflowx-doors/src/lib.rs:9: an include! this check cannot read, so it refuses it: include!(\"../../ironflowx-authz/src/folder.rs\");\n\
         crates/ironflowx-doors/src/lib.rs:10: a #[path] this check cannot read, so it refuses it: #[path = \"../.git/helper.rs\"]\n\
         crates/ironflowx-doors/src/../../ironflowx-authz/src/helpers.rs:1: fn h(id: KeyId) { SubmitAs::key(id); }\n\
         crates/ironflowx-doors/src/../../ironflowx-authz/src/paths.rs:1: fn p(id: KeyId) { SubmitAs::key(id); }\n"
    );
}

#[test]
fn every_rule_refuses_a_path_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"#[path = "sub/ok.rs"]
mod ok;
#[path = "cases.inc"]
mod cases;
#[cfg_attr(feature = "x", path = "missing.rs")]
mod missing;
#[path = r"sub/ok.rs"] mod again;
#[cfg_attr(feature = "x", path = $p)]
mod forwarded;
macro_rules! hash { () => { # }; }
#[cfg_attr(feature = "x", path = "missing2.rs")] mod m2;
#[path = "sub"] mod external { mod ok; }
#[path = "./lib.rs"] mod itself;
#[path = "gone.rs"] use std::fmt; mod after_use;
#[path = "gone.rs"] fn f() { mod in_body; }
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/ok.rs"), "fn ok() {}\n").unwrap();
    for rule in [
        "event-clock",
        "key-attribution",
        "digest-codec",
        "engine-event",
        "engine-attribution",
    ] {
        let out = check(dir.path(), &[rule, "."]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        let expected: String = [3, 5, 8, 11]
            .iter()
            .map(|n| {
                format!(
                    "./lib.rs:{n}: a #[path] this check cannot read, so it refuses it: {}\n",
                    source.lines().nth(n - 1).unwrap()
                )
            })
            .collect();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
}

#[test]
fn a_load_in_a_doc_example_counts() {
    let dir = tempfile::tempdir().unwrap();
    let source = "/// Mentions `include!(\"cases.inc\")` in prose.\n/// ```\n/// include!(\"cases.inc\");\n/// #[path = \"cases.inc\"] mod cases;\n/// mod other;\n/// mod inline {}\n/// ```\nfn a() {}\n";
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "lib.rs:3: /// include!(\"cases.inc\");\n\
             lib.rs:4: /// #[path = \"cases.inc\"] mod cases;\n\
             lib.rs:5: /// mod other;\n",
            "{rule}"
        );
    }
}

#[test]
fn findings_print_in_line_order() {
    let dir = tempfile::tempdir().unwrap();
    let source = "fn a() {}\ninclude!(\"a.inc\");\nfn b() {}\nfn c() {}\nfn d() { Self::key(); }\nfn e() {}\nfn f() {}\nfn g() {}\n#[doc = concat!(\"x\")]\nfn h() {}\n";
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let out = check(dir.path(), &["key-attribution", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "lib.rs:2: an include! this check cannot read, so it refuses it: include!(\"a.inc\");\n\
         lib.rs:5: fn d() { Self::key(); }\n\
         lib.rs:9: a doc value this check cannot read, so it refuses it: #[doc = concat!(\"x\")]\n"
    );
}

#[test]
fn key_and_event_checks_read_examples_as_rustdoc_builds_them() {
    let dir = tempfile::tempdir().unwrap();
    // Quoted and trailing tags, a common indent with an unmatched quote, exclusive cfg_attr
    // fences, outer and inner module docs joined, an item's docs after a module's, a `doc =`
    // indented past prose, an item's docs kept from the next module's, an indented block, a Rust
    // tag after another, prose under a `doc =`'s indent, outer docs inside a module's body kept
    // from its own, a function's inner docs joined, and an attribute's docs after inner ones.
    let source = r##"/// ```"rust"
/// Self::key(); engine_event();
/// ```
pub fn a() {}
/// ```no_run,example
/// Self::key(); engine_event();
/// ```
pub fn b() {}
/// ```example,no_run
/// Self::key(); engine_event();
/// ```
pub fn c() {}
#[doc = r#"
    Prose with a "quote.
    ```rust
    Self::key(); engine_event();
    ```
"#]
pub fn d() {}
#[cfg_attr(any(), doc = "```text")]
#[cfg_attr(all(), doc = "```rust")]
/// Self::key(); engine_event();
/// ```
pub fn e() {}
/// ```rust
pub mod f {
    //! Self::key(); engine_event();
    //! ```
}
pub mod g {
    //! ```text
    /// ```
    /// Self::key(); engine_event();
    /// ```
    pub fn h() {}
}
/// Prose.
#[doc = "    ```
    Self::key(); engine_event();
    ```"]
pub fn i() {}
/// ```rust
pub struct S;
pub mod j {
    //! Self::key(); engine_event();
    //! ```
}
/// ```rust
pub mod k {
    #![doc = "Self::key(); engine_event();"]
    //! ```
}
/// Prose.
///
///     Self::key(); engine_event();
pub fn l() {}
/// ```example,rust
/// Self::key(); engine_event();
/// ```
pub fn m() {}
#[doc = "Prose."]
///
///    Self::key(); engine_event();
pub fn n() {}
///Prose.
#[doc = "x"]
pub fn o() {}
/// ```rust
pub mod p {
    /// Self::key(); engine_event();
    /// ```
    pub fn q() {}
}
/// ```rust
pub mod r {
    #[doc = "Self::key(); engine_event();"]
    /// ```
    pub fn s() {}
}
/// ```rust
pub fn u(_: [u8; 1]) {
    //! Self::key(); engine_event();
    //! ```
}
pub mod v {
    #![doc = "```text"]
    #[doc = "```"]
    #[doc = "Self::key(); engine_event();"]
    #[doc = "```"]
    pub fn w() {}
}"##;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    for rule in ["key-attribution", "engine-event"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        // rustdoc tests each but lines 10, 39, 45, 63, 70 and 76.
        let expected: String = [2, 6, 16, 22, 27, 33, 50, 55, 58, 82, 88]
            .iter()
            .map(|n| format!("lib.rs:{n}: {}\n", source.lines().nth(n - 1).unwrap()))
            .collect();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
}

#[test]
fn a_loaded_file_s_modules_are_checked_where_rustc_finds_them() {
    let dir = tempfile::tempdir().unwrap();
    let key = "fn k(id: KeyId) { SubmitAs::key(id); }\n";
    let support = "crates/ironflowx-authz/src/support";
    let mod_rs = "pub mod child;\nmod inner {\n    fn f() {}\n    #[path = \"helper.rs\"]\n    mod helper;\n}\nmod gone;\npub mod nested;\n#[path = \"elsewhere\"]\nmod moved {\n    mod m;\n}\nmod quiet {\n    #![path = \"loud\"]\n    mod q;\n}\ninclude!(\"more/inc.rs\");\nmod target;\nmacro_rules! named { ($n:ident) => { mod $n; }; }\n#[path = \"elsewhere\"]\nmod twice {\n    #![path = \"loud\"]\n    mod q;\n}\n";
    let child = format!(
        "{key}mod deep {{\n    #[path = \"d.rs\"]\n    mod d;\n}}\n#[path = \"far\"]\nmod far {{\n    mod f;\n}}\nmod grand;\n"
    );
    fs::create_dir_all(dir.path().join("crates/ironflowx-doors/src")).unwrap();
    fs::write(
        dir.path().join("crates/ironflowx-doors/src/lib.rs"),
        "#[path = \"../../ironflowx-authz/src/support/mod.rs\"]\nmod support;\n",
    )
    .unwrap();
    // rustc compiles each of these from the support module the doors crate loads, and neither
    // `helper.rs` nor `far/../f.rs` beside the files that name them.
    for (file, source) in [
        ("mod.rs", mod_rs),
        ("child.rs", &child),
        ("child/deep/d.rs", key),
        ("far/f.rs", key),
        ("child/grand.rs", key),
        ("helper.rs", "fn decoy(id: KeyId) { SubmitAs::key(id); }\n"),
        ("inner/helper.rs", key),
        ("nested/mod.rs", &format!("{key}mod leaf;\n")),
        ("nested/leaf.rs", key),
        ("elsewhere/m.rs", key),
        ("loud/q.rs", key),
        ("more/inc.rs", "mod sub;\n"),
        ("more/sub.rs", key),
        ("target/mod.rs", "fn t() {}\n"),
    ] {
        let file = dir.path().join(support).join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let out = check(dir.path(), &["key-attribution", "crates"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let loaded = "crates/ironflowx-doors/src/../../ironflowx-authz/src/support";
    let expected: String = [
        "mod.rs:18: a mod this check cannot read, so it refuses it: mod target;",
        "mod.rs:19: a mod this check cannot read, so it refuses it: macro_rules! named { ($n:ident) => { mod $n; }; }",
        "mod.rs:23: a mod this check cannot read, so it refuses it:     mod q;",
        "child.rs:1",
        "child/deep/d.rs:1",
        "far/f.rs:1",
        "child/grand.rs:1",
        "inner/helper.rs:1",
        "nested/mod.rs:1",
        "nested/leaf.rs:1",
        "elsewhere/m.rs:1",
        "loud/q.rs:1",
        "more/sub.rs:1",
    ]
    .iter()
    .map(|f| {
        let tail = if f.contains(": ") {
            ""
        } else {
            ": fn k(id: KeyId) { SubmitAs::key(id); }"
        };
        format!("{loaded}/{f}{tail}\n")
    })
    .collect();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn a_path_in_an_inline_module_resolves_as_rustc_does() {
    let dir = tempfile::tempdir().unwrap();
    let doors = dir.path().join("crates/ironflowx-doors");
    let inline = |file: &str| format!("mod inner {{\n    #[path = \"{file}\"]\n    mod x;\n}}\n");
    // The walk cannot tell a crate root from a module by its name or place, so a file's inline
    // modules may sit beside it, as a crate root's or a `#[path]` file's do, or under its name, as
    // a `mod` file's do: each link to a text file, named as a Rust file, is refused where a load
    // may read it.
    for (file, source) in [
        (
            "src/lib.rs",
            Some(inline("y.rs") + "#[path = \"foo.rs\"]\nmod again;\n"),
        ),
        ("src/inner/y.rs", Some(String::new())),
        ("src/lib/inner/y.rs", None),
        ("tests/t.rs", Some(inline("z.rs"))),
        ("tests/inner/z.rs", Some(String::new())),
        ("tests/t/inner/z.rs", None),
        ("src/foo.rs", Some(inline("w.rs"))),
        ("src/foo/inner/w.rs", Some(String::new())),
        ("src/bar.rs", Some(inline("v.rs"))),
        ("src/bar/inner/v.rs", Some(String::new())),
    ] {
        let file = doors.join(file);
        match source {
            Some(source) => {
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, source).unwrap();
            }
            None => {
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(dir.path().join("notes.txt"), file).unwrap();
            }
        }
    }
    fs::write(dir.path().join("notes.txt"), "").unwrap();
    let out = check(
        dir.path(),
        &[
            "key-attribution",
            "crates/ironflowx-doors/src",
            "crates/ironflowx-doors/tests/t.rs",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "crates/ironflowx-doors/src/lib.rs:2: a #[path] this check cannot read, so it refuses it:     #[path = \"y.rs\"]\n\
         crates/ironflowx-doors/src/foo.rs:2: a #[path] this check cannot read, so it refuses it:     #[path = \"w.rs\"]\n\
         crates/ironflowx-doors/tests/t.rs:2: a #[path] this check cannot read, so it refuses it:     #[path = \"z.rs\"]\n"
    );
}

#[test]
fn a_path_allowance_stays_in_its_own_crate() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        (
            "crates/ironflowx-events/tests/rules.rs",
            "pub fn helper() { from_event_clock(); }\n",
        ),
        (
            "crates/ironflowx-store/tests/shared.rs",
            "#[path = \"../../ironflowx-events/tests/rules.rs\"]\nmod rules;\n",
        ),
        (
            "crates/ironflowx-core/src/who.rs",
            "/// ```\n/// Maker::engine();\n/// ```\npub struct Who;\nfn k(id: KeyId) { SubmitAs::key(id); }\n",
        ),
        ("crates/ironflowx-core/src/lib.rs", "mod who;\n"),
        (
            "crates/ironflowx-doors/src/lib.rs",
            "#[path = \"../../ironflowx-core/src/who.rs\"]\nmod who;\n",
        ),
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    for (rule, expected) in [
        (
            "event-clock",
            "crates/ironflowx-store/tests/../../ironflowx-events/tests/rules.rs:1: pub fn helper() { from_event_clock(); }\n",
        ),
        (
            "engine-attribution",
            "crates/ironflowx-doors/src/../../ironflowx-core/src/who.rs:2: /// Maker::engine();\n",
        ),
        // Core's own `mod who;` is the walk's, under core's allowance.
        (
            "key-attribution",
            "crates/ironflowx-doors/src/../../ironflowx-core/src/who.rs:5: fn k(id: KeyId) { SubmitAs::key(id); }\n",
        ),
    ] {
        let out = check(dir.path(), &[rule, "crates"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
    // A crate root the walk reads by a link has no allowance where the link leads.
    fs::create_dir_all(dir.path().join("crates/client/src")).unwrap();
    std::os::unix::fs::symlink(
        "../../ironflowx-events/tests/rules.rs",
        dir.path().join("crates/client/src/lib.rs"),
    )
    .unwrap();
    // The finding prints once, where the walk first reads it.
    let out = check(dir.path(), &["event-clock", "crates"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "crates/client/src/lib.rs:1: pub fn helper() { from_event_clock(); }\n"
    );
    fs::remove_file(dir.path().join("crates/client/src/lib.rs")).unwrap();
    // The walk's own spelling from `./` keeps the allowance...
    let out = check(dir.path(), &["event-clock", "./crates/ironflowx-events"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // ...and a load spelled where the file lies still loads it without.
    for (file, source) in [
        (
            "crates/ironflowx-events/tests/other.rs",
            "#[path = \"rules.rs\"]\nmod rules;\n",
        ),
        (
            "crates/ironflowx-core/src/extra.rs",
            "#[path = \"who.rs\"]\nmod again;\n",
        ),
    ] {
        fs::write(dir.path().join(file), source).unwrap();
    }
    for (rule, expected) in [
        (
            "event-clock",
            "./crates/ironflowx-events/tests/rules.rs:1: pub fn helper() { from_event_clock(); }\n",
        ),
        (
            "engine-attribution",
            "./crates/ironflowx-core/src/who.rs:2: /// Maker::engine();\n",
        ),
    ] {
        let out = check(dir.path(), &[rule, "."]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
}

#[test]
fn a_walked_file_is_the_walk_s_however_its_root_is_spelled() {
    let dir = tempfile::tempdir().unwrap();
    let tests = dir.path().join("crates/ironflowx-events/tests");
    fs::create_dir_all(&tests).unwrap();
    fs::write(tests.join("integration.rs"), "mod rules;\n").unwrap();
    fs::write(
        tests.join("rules.rs"),
        "pub fn helper() { from_event_clock(); }\n",
    )
    .unwrap();
    // `rules.rs`, walked, keeps its allowance, though `integration.rs` names it from another
    // spelling of the same directory.
    let absolute = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("crates/ironflowx-events/tests");
    let relative = std::path::PathBuf::from("crates/ironflowx-events/tests");
    for (a, b) in [(&absolute, &relative), (&relative, &absolute)] {
        let (a, b) = (a.join("integration.rs"), b.join("rules.rs"));
        let out = check(
            dir.path(),
            &["event-clock", a.to_str().unwrap(), b.to_str().unwrap()],
        );
        assert_eq!(out.status.code(), Some(0), "{a:?} {b:?}: {out:?}");
    }
}

#[test]
fn every_rule_refuses_a_mod_whose_path_a_macro_fills_in() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"macro_rules! module { ($m:meta) => { #[$m] mod helper; }; }
macro_rules! discard { ($(#[$m:meta])*) => {}; }
macro_rules! outer { ($m:meta) => { #[$m] mod outer { mod inner; } }; }
macro_rules! inner { ($m:meta) => { mod m { #![$m] mod child; } }; }
macro_rules! later { ($m:meta) => { #[$m] use x; mod a; #[$m] fn g() { mod b; } }; }
macro_rules! hashed { ($a:tt) => { # $a mod h; }; }
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    let line = |n: usize, what: &str| {
        format!(
            "./lib.rs:{n}: {what} this check cannot read, so it refuses it: {}\n",
            source.lines().nth(n - 1).unwrap()
        )
    };
    let forwarded = "an attribute a macro fills in, which";
    for rule in [
        "event-clock",
        "key-attribution",
        "digest-codec",
        "engine-event",
        "engine-attribution",
    ] {
        let out = check(dir.path(), &[rule, "."]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        // The doc-reading rules also refuse the attribute itself; the matcher's binding forwards
        // nothing.
        let expected = if matches!(rule, "event-clock" | "digest-codec") {
            [
                line(1, "a #[path]"),
                line(3, "a mod"),
                line(4, "a mod"),
                line(6, "a #[path]"),
            ]
            .concat()
        } else {
            [
                line(1, forwarded),
                line(1, "a #[path]"),
                line(3, forwarded),
                line(3, "a mod"),
                line(4, forwarded),
                line(4, "a mod"),
                line(5, forwarded),
                line(6, forwarded),
                line(6, "a #[path]"),
            ]
            .concat()
        };
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{rule}");
    }
}

#[test]
fn fence_tags_read_as_rustdoc_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    // Whether rustdoc 1.100 tests each, from `cargo test --doc -- --list`.
    let tags = [
        ("E0123", false),
        ("compile_fail,E0123", true),
        ("E0123,example", false),
        ("edition2018", true),
        ("edition2018,example", false),
        ("\"example rust\"", false),
        ("\"rust\" example", true),
        ("\" rust \"", false),
        ("\"\"", false),
        ("example,ignore", false),
        ("ignore,example", true),
        ("ignore-foo,example", true),
        ("custom,rust", false),
        ("rust example", true),
        ("{.x} example", false),
        ("(rust) example", false),
        ("rust,(x", false),
        ("rust(note)foo", true),
        ("rust{class=\"a}b\"}", true),
        ("rust,example,no_run", false),
        ("rust,\"unfinished", false),
        ("rust,{invalid}", false),
        ("no_run(note)foo", true),
        ("rust(foo)bar (explanation)", true),
        ("{class=\"a}b\"}", true),
        ("rust\"example\"", false),
        ("no_run, {invalid}", false),
        ("no_run,example,should_panic", false),
        ("compile_fail,example,ignore", false),
        ("rust,example,ignore", false),
        ("compile_fail,E0001,ignore", false),
        ("rust (example (works))", false),
        ("text\"rust\"", false),
        ("unknown,rust,should_panic", false),
        ("rust {class=\"}\"} custom", false),
        ("rust2018", true),
        ("example,rust2018", false),
        ("editionfoo", true),
        ("example,editionfoo", false),
        ("rust,example", true),
        ("example,rust", true),
        ("no_run,example", true),
        ("example,no_run", false),
        ("example,compile_fail", false),
        ("compile_fail,example", true),
        ("example,rust,no_run", false),
        ("rust,ignore-x86,example", true),
        ("example,test_harness", false),
        ("rust,test_harness,example,no_run", false),
        ("\"rust\"", true),
        ("\"rust\",example", true),
        ("\"\"", false),
        ("\" rust \"", false),
        ("rust{.cls}", true),
        ("rust {.cls}", true),
        ("{.cls}", true),
        ("{.cls rust}", false),
        ("rust {.}", false),
        ("rust{key=v}", true),
        ("rust {class=v}", true),
        ("rust (", false),
        ("rust,(note", false),
        ("rust, (note) ,no_run", true),
        ("rust,custom", false),
        ("custom", false),
        ("rust,\"a b\"", true),
        ("rust)", false),
        ("rust=x", false),
        ("rust é", false),
        ("é", false),
        ("rust.x", false),
        ("rust:x", false),
        ("-rust", false),
        ("rust,", true),
        (",,rust,,", true),
        ("rust ignore", true),
        ("ignore", true),
        ("should_panic,text", true),
        ("text,should_panic", false),
        ("E0001", false),
        ("compile_fail,E0001", true),
        ("rust,E0001", true),
        ("rustfuture", true),
        ("rust2027", false),
        ("edition", true),
        ("RUST", false),
        ("rust,example,ignore-x86", false),
        ("rust,example,should_panic", false),
        ("rust,example,compile_fail", true),
        ("ignore,-x", true),
        ("ignore,a.b", true),
        ("ignore\tx", true),
        ("{.a\"b\"=c}", false),
        ("{\"\"=x}", false),
        ("{k=(}", false),
        ("{k=\"\"}", false),
        ("{k=v\"x\"=y}", false),
        ("{(}", false),
        ("{ab\"=c\"}", false),
        ("{ab c}", false),
        ("eedition\"\"", false),
        ("\"rust\"edition", false),
        ("(x)", true),
        ("ignore,.x", false),
        ("example,standalone_crate", false),
        ("rust,example,standalone_crate", true),
        ("rust,example,test_harness", true),
    ];
    let source: String = tags
        .iter()
        .enumerate()
        .map(|(i, (tag, _))| {
            format!("/// ```{tag}\n/// Self::key();\n/// ```\npub fn f{i}() {{}}\n")
        })
        .collect();
    fs::write(dir.path().join("lib.rs"), &source).unwrap();
    let out = check(dir.path(), &["key-attribution", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let expected: String = tags
        .iter()
        .enumerate()
        .filter(|(_, (_, test))| *test)
        .map(|(i, _)| format!("lib.rs:{}: /// Self::key();\n", 4 * i + 2))
        .collect();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn an_item_s_docs_are_rustdoc_s_whatever_its_head() {
    let dir = tempfile::tempdir().unwrap();
    // rustdoc joins a function's outer docs to its body's inner docs past a const argument's
    // braces, and a crate's inner docs stay its own: the function's prose is no example.
    for (source, expected) in [
        (
            "pub struct Count<const N: usize>;\n/// ```rust\npub fn sample() -> Count<{ 1 + 1 }> {\n    //! Self::key();\n    //! ```\n    Count\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
        (
            "//! ```rust\npub fn guide() {\n    //! Prose may name Self::key();\n}\n",
            "",
        ),
        // A `where` clause's `,`, as rustfmt writes it, does not end the head.
        (
            "/// ```rust\npub fn f<T>()\nwhere\n    T: Copy,\n{\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:6:     //! Self::key();\n",
        ),
        (
            "/// ```rust\npub trait Tr<F: Fn() -> u8, const N: usize = { 1 }> {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:3:     //! Self::key();\n",
        ),
        // A comparison in a const argument is no generic's bracket.
        (
            "pub struct B<const V: bool, const W: bool>;\n/// ```rust\npub fn demo() -> B<{ 2 > 1 }, { 1 < 2 }> {\n    //! Self::key();\n    //! ```\n    B\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
        (
            "pub struct C<const V: bool>;\n/// ```rust\npub fn demo() -> C<{ 1 < 2 }> {\n    //! Self::key();\n    //! ```\n    C\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
        // A field's docs end at the struct's closing brace.
        (
            "pub struct S {\n    /// ```\n    /// Self::key();\n    /// ```\n    pub x: u8,\n}\n",
            "lib.rs:3:     /// Self::key();\n",
        ),
        // Nor is a brace in an array type's length.
        (
            "/// ```rust\npub fn demo() -> [u8; { 1 }] {\n    //! Self::key();\n    //! ```\n    [0]\n}\n",
            "lib.rs:3:     //! Self::key();\n",
        ),
        // A comparison in a macro's parentheses is no generic's bracket...
        (
            "macro_rules! ty { ($e:expr) => { u8 } }\n/// ```\npub fn f(_: ty!(1 < 2)) {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
        // A function that never returns has its body after `!`...
        (
            "/// ```\npub fn diverge() -> ! {\n    //! Self::key();\n    //! ```\n    loop {}\n}\n",
            "lib.rs:3:     //! Self::key();\n",
        ),
        // ...and a macro call's docs end with it.
        (
            "#[macro_export]\nmacro_rules! generate { () => { pub struct Example; } }\n/// Generated types.\ncrate::r#generate! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "macro_rules! generate { () => { pub struct Example; } }\n/// Generated types.\nr#generate! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:6:     //! Self::key();\n",
        ),
        // A type a macro names is no macro call...
        (
            "macro_rules! ty { () => { W } }\npub struct W;\n/// ```\nimpl ty!() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:5:     //! Self::key();\n",
        ),
        (
            "pub unsafe trait Tr {}\nmacro_rules! ty { () => { W } }\npub struct W;\n/// ```\nunsafe impl Tr for ty!() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:6:     //! Self::key();\n",
        ),
        // ...nor one named by a path from the crate root...
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! ty { () => { W } }\npub struct W;\n/// ```\nimpl ::api::ty!() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        // ...a raw name's braces are a macro's too...
        (
            "macro_rules! ty { () => { u8 } }\n/// ```\npub fn f() -> r#ty! {} {\n    //! Self::key();\n    //! ```\n    0\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
        // ...a macro variable may name a path's part...
        (
            "#[macro_export]\nmacro_rules! generate { () => { pub struct Example; } }\nmacro_rules! make { ($m:ident) => {\n/// Generated type.\n$crate::$m! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(generate);\n",
            "lib.rs:8:     //! Self::key();\n",
        ),
        (
            "#[macro_export]\nmacro_rules! generate { () => { pub struct Example; } }\nmacro_rules! make { ($m:ident) => {\n/// ```\n$crate::$m! {}\n/// Function docs.\npub fn f() {\n    //! Self::key();\n    //! More prose.\n}\n}; }\nmake!(generate);\n",
            "",
        ),
        (
            "macro_rules! generate { () => { pub struct Example; } }\nmacro_rules! make { ($m:ident) => {\n/// Generated type.\n$m! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(generate);\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! generate { () => { pub struct Example; } }\nmacro_rules! make { ($root:ident) => {\n/// ```\n::$root::generate! {}\n/// Function docs.\npub fn f() {\n    //! Self::key();\n    //! More prose.\n}\n}; }\nmake!(api);\n",
            "",
        ),
        // ...and one before `::` may be a keyword (`impl`), so that head is refused...
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! ty { () => { W } }\npub struct W;\nmacro_rules! make { ($impl:tt) => {\n/// ```\n$impl ::api::ty!() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(impl);\n",
            "lib.rs:7: docs whose item a macro hides, which this check cannot read, so it refuses it: $impl ::api::ty!() {\n",
        ),
        // ...whatever its body holds and whether a build holds its docs: a macro may supply the
        // body, and the check does not ask (a listed limit)...
        (
            "extern crate self as api;\npub struct W;\nmacro_rules! make {\n    ($k:tt, $body:tt) => {\n        /// ```\n        $k ::api::W $body\n    };\n}\nmake!(impl, {\n    //! Self::key();\n    //! ```\n});\n",
            "lib.rs:6: docs whose item a macro hides, which this check cannot read, so it refuses it:         $k ::api::W $body\n",
        ),
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! ty { () => { W } }\npub struct W;\nmacro_rules! make { ($impl:tt) => {\n#[cfg_attr(all(a, b, c, d, e, f, g, h, i, j, k), doc = \"```\")]\n$impl ::api::ty!() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(impl);\n",
            "lib.rs:6: a doc value this check cannot read, so it refuses it: #[cfg_attr(all(a, b, c, d, e, f, g, h, i, j, k), doc = \"```\")]\nlib.rs:7: docs whose item a macro hides, which this check cannot read, so it refuses it: $impl ::api::ty!() {\n",
        ),
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! ty { () => { W } }\npub struct W;\nmacro_rules! make { ($impl:tt) => {\n#[cfg_attr(any(), doc = \"```\")]\n$impl ::api::ty!() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(impl);\n",
            "lib.rs:7: docs whose item a macro hides, which this check cannot read, so it refuses it: $impl ::api::ty!() {\n",
        ),
        (
            "extern crate self as api;\n#[macro_export]\nmacro_rules! ty { () => { W } }\npub struct W;\nmacro_rules! make { ($impl:tt) => {\n/// Documented type.\n$impl ::api::ty!() {}\n}; }\nmake!(impl);\n",
            "lib.rs:7: docs whose item a macro hides, which this check cannot read, so it refuses it: $impl ::api::ty!() {}\n",
        ),
        // ...as is a repetition after the docs, which may hold an attribute before the head...
        (
            "extern crate self as api;\npub struct W;\nmacro_rules! make { ($($lint:ident)?; $k:tt, $body:tt) => {\n/// ```\n$(#[allow($lint)])?\n$k ::api::W $body\n}; }\nmake!(dead_code; impl, {\n    //! Self::key();\n    //! ```\n});\n",
            "lib.rs:5: docs whose item a macro hides, which this check cannot read, so it refuses it: $(#[allow($lint)])?\n",
        ),
        (
            "macro_rules! make { ($($l:ident)?) => {\n/// ```\n$(#[allow($l)])?\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n}; }\nmake!(dead_code);\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it: $(#[allow($l)])?\n",
        ),
        // ...or ends, with the docs inside it...
        (
            "extern crate self as api;\npub struct W;\nmacro_rules! make { ($($lint:ident)?; $k:tt, $body:tt) => {\n$(\n/// ```\n#[allow($lint)]\n)?\n$k ::api::W $body\n}; }\nmake!(dead_code; impl, {\n    //! Self::key();\n    //! ```\n});\n",
            "lib.rs:7: docs whose item a macro hides, which this check cannot read, so it refuses it: )?\n",
        ),
        // ...as are docs any other `)` or `]` closes before a body, which a macro may put before
        // any item: forwarded, they join its inner docs...
        (
            "macro_rules! document { ([$($d:tt)*] $i:item) => { $($d)* $i }; }\ndocument! {\n    [/** ``` */]\n    pub fn f() {\n        //! struct Marker;\n        //! impl Marker { fn key() {} }\n        //! Marker::key();\n        //! ```\n    }\n}\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it:     [/** ``` */]\n",
        ),
        (
            "macro_rules! document { (($($d:tt)*) $i:item) => { $($d)* $i }; }\ndocument! {\n    (/** ``` */)\n    pub fn f() {\n        //! struct Marker;\n        //! impl Marker { fn key() {} }\n        //! Marker::key();\n        //! ```\n    }\n}\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it:     (/** ``` */)\n",
        ),
        (
            "pub fn f() -> [u8; stringify!(/** ``` */ token).len()] {\n    //! Prose mentions Marker::key().\n    todo!()\n}\n",
            "lib.rs:1: docs whose item a macro hides, which this check cannot read, so it refuses it: pub fn f() -> [u8; stringify!(/** ``` */ token).len()] {\n",
        ),
        (
            "pub fn f() -> [u8; stringify!(/** ```text */).len()] {\n    //! ```\n    //! struct Marker;\n    //! impl Marker { fn key() {} }\n    //! Marker::key();\n    //! ```\n    todo!()\n}\n",
            "lib.rs:1: docs whose item a macro hides, which this check cannot read, so it refuses it: pub fn f() -> [u8; stringify!(/** ```text */).len()] {\nlib.rs:5:     //! Marker::key();\n",
        ),
        (
            "pub fn f() -> [u8; stringify![/** ```text */].len()] {\n    //! ```\n    //! struct Marker;\n    //! impl Marker { fn key() {} }\n    //! Marker::key();\n    //! ```\n    todo!()\n}\n",
            "lib.rs:1: docs whose item a macro hides, which this check cannot read, so it refuses it: pub fn f() -> [u8; stringify![/** ```text */].len()] {\nlib.rs:5:     //! Marker::key();\n",
        ),
        // ...or a `}`, which a brace group's docs reach alike...
        (
            "macro_rules! document { ({$($d:tt)*} $i:item) => { $($d)* $i }; }\ndocument! {\n    {/** ``` */}\n    pub fn f() {\n        //! struct Marker;\n        //! impl Marker { fn key() {} }\n        //! Marker::key();\n        //! ```\n    }\n}\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it:     {/** ``` */}\n",
        ),
        (
            "pub fn f() -> [u8; stringify!{/** ```text */}.len()] {\n    //! ```\n    //! struct Marker;\n    //! impl Marker { fn key() {} }\n    //! Marker::key();\n    //! ```\n    todo!()\n}\n",
            "lib.rs:1: docs whose item a macro hides, which this check cannot read, so it refuses it: pub fn f() -> [u8; stringify!{/** ```text */}.len()] {\nlib.rs:5:     //! Marker::key();\n",
        ),
        // ...where a `,` ends a field's docs, which none joins...
        (
            "pub struct Pair(/** First coordinate. */ pub u8, pub u8);\n",
            "",
        ),
        // ...though a macro may forward docs a `,` ends (a listed limit)...
        (
            "macro_rules! document { ($d:tt $e:tt, $i:item) => { $d $e $i }; }\ndocument! {\n    /** ``` */,\n    pub fn f() {\n        //! struct Marker;\n        //! impl Marker { fn key() {} }\n        //! Marker::key();\n        //! ```\n    }\n}\n",
            "",
        ),
        // ...and so even where nothing joins them, as in `stringify!`'s input (a listed limit),
        // where docs are also read as docs...
        (
            "pub const HELP: &str = stringify!(\n    /// Header\n);\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it: );\n",
        ),
        (
            "macro_rules! help { ($($x:ident)*) => { $(\n    pub const $x: &str = stringify!(\n        /// Header\n    );\n)* }; }\nhelp!(HELP);\n",
            "lib.rs:4: docs whose item a macro hides, which this check cannot read, so it refuses it:     );\n",
        ),
        (
            "(\n    /// Header\n)\n",
            "lib.rs:3: docs whose item a macro hides, which this check cannot read, so it refuses it: )\n",
        ),
        (
            "pub const HELP: &str = stringify!($(/** Header */ field)*);\n",
            "lib.rs:1: docs whose item a macro hides, which this check cannot read, so it refuses it: pub const HELP: &str = stringify!($(/** Header */ field)*);\n",
        ),
        (
            "pub const HELP: &str = stringify!(\n    /// ```rust\n    /// Marker::key();\n    /// ```\n);\n",
            "lib.rs:3:     /// Marker::key();\nlib.rs:5: docs whose item a macro hides, which this check cannot read, so it refuses it: );\n",
        ),
        // ...and a field's, a match arm's or a matcher's alike, which the check does not tell
        // apart (a listed limit)...
        (
            "macro_rules! accepts {\n    (\n        /// Header\n        $($tail:tt)*\n    ) => { pub struct S; };\n}\naccepts! {\n    /// Header\n    end\n}\n",
            "lib.rs:4: docs whose item a macro hides, which this check cannot read, so it refuses it:         $($tail:tt)*\nlib.rs:9: docs whose item a macro hides, which this check cannot read, so it refuses it:     end\n",
        ),
        (
            "pub mod api { pub struct Value; }\nmacro_rules! wrap { ($m:ident) => {\n    pub enum Wrapper {\n        Item(\n            /// Stores the value.\n            $m::Value\n        )\n    }\n}; }\nwrap!(api);\n",
            "lib.rs:6: docs whose item a macro hides, which this check cannot read, so it refuses it:             $m::Value\n",
        ),
        // ...but not where `:` and `::` are apart (a field's type)...
        (
            "macro_rules! make { ($field:ident) => {\npub struct S {\n    /// Stores the value.\n    $field: ::core::primitive::u8,\n}\n}; }\nmake!(value);\n",
            "",
        ),
        // ...nor does a keyword head before `::` (`unsafe impl ::api::Tr`)...
        (
            "extern crate self as api;\npub unsafe trait Tr {}\nmacro_rules! ty { () => { u8 } }\n/// ```\nunsafe impl ::api::Tr for ty!() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:6:     //! Self::key();\n",
        ),
        // ...a keyword of a later edition may name a macro in an earlier one...
        (
            "#[macro_export]\nmacro_rules! gen { () => { pub struct Example; } }\n/// Generated type.\ngen! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "#[macro_export]\nmacro_rules! async { () => { pub struct Example; } }\n/// Generated type.\nasync! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "#[macro_export]\nmacro_rules! await { () => { pub struct Example; } }\n/// Generated type.\nawait! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "#[macro_export]\nmacro_rules! dyn { () => { pub struct Example; } }\n/// Generated type.\ndyn! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        (
            "#[macro_export]\nmacro_rules! try { () => { pub struct Example; } }\n/// Generated type.\ntry! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:7:     //! Self::key();\n",
        ),
        // ...a name and one `:` open no path (a macro's input)...
        (
            "pub trait T {}\nmacro_rules! ty { () => { u8 } }\nmacro_rules! impl_for {\n    ($(#[$doc:meta])* $tr:ident: $ty:ty { $($body:tt)* }) => {\n        $(#[$doc])*\n        impl $tr for $ty { $($body)* }\n    };\n}\nimpl_for! {\n    /// ```\n    T:&ty!() {\n        //! Self::key();\n        //! ```\n    }\n}\n",
            "lib.rs:5: an attribute a macro fills in, which this check cannot read, so it refuses it:         $(#[$doc])*\nlib.rs:12:         //! Self::key();\n",
        ),
        (
            "extern crate self as api;\npub trait T {}\n#[macro_export]\nmacro_rules! ty { () => { u8 } }\nmacro_rules! impl_for {\n    ($(#[$doc:meta])* $tr:ident: $ty:ty { $($body:tt)* }) => {\n        $(#[$doc])*\n        impl $tr for $ty { $($body)* }\n    };\n}\nmacro_rules! make { ($tr:ident) => {\nimpl_for! {\n    /// ```\n    $tr: ::api::ty!() {\n        //! Self::key();\n        //! ```\n    }\n}\n}; }\nmake!(T);\n",
            "lib.rs:7: an attribute a macro fills in, which this check cannot read, so it refuses it:         $(#[$doc])*\nlib.rs:15:         //! Self::key();\n",
        ),
        // ...nor is a call by a path from the crate root, or from `$crate`.
        (
            "#[macro_export]\nmacro_rules! generate { () => { pub struct Example; } }\nmacro_rules! make {\n    () => {\n        /// Generated types.\n        $crate::generate! {}\n        /// ```\n        pub fn f() {\n            //! Self::key();\n            //! ```\n        }\n    };\n}\nmake!();\n",
            "lib.rs:9:             //! Self::key();\n",
        ),
        (
            "/// Thread state.\n::std::thread_local! {}\n/// ```\npub fn f() {\n    //! Self::key();\n    //! ```\n}\n",
            "lib.rs:5:     //! Self::key();\n",
        ),
        // ...nor are a macro's braces the body.
        (
            "macro_rules! ty { ($e:expr) => { u8 } }\n/// ```\npub fn f() -> ty! {1 < 2} {\n    //! Self::key();\n    //! ```\n    0\n}\n",
            "lib.rs:4:     //! Self::key();\n",
        ),
    ] {
        fs::write(dir.path().join("lib.rs"), source).unwrap();
        let out = check(dir.path(), &["key-attribution", "lib.rs"]);
        let code = if expected.is_empty() { 0 } else { 1 };
        assert_eq!(out.status.code(), Some(code), "{source}: {out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{source}");
    }
}

#[test]
fn doc_text_is_read_as_rustdoc_cleans_and_parses_it() {
    let dir = tempfile::tempdir().unwrap();
    // Whether rustdoc 1.100 compiles the marker, from `rustdoc --test` with an undefined name in
    // its place, with and without `--cfg alt`.
    for (source, expected) in [
        // A footnote's example is a test.
        (
            "/// See this[^1].\n///\n/// [^1]:\n///     ```rust\n///     Self::key();\n///     ```\npub fn demo() {}\n",
            "lib.rs:5: ///     Self::key();\n",
        ),
        // A block doc keeps a `*` that not every line opens with, so the indent is a code block's.
        (
            "/**\n Example:\n \n     *&mut { Self::key(); 0 } = 1;\n Other prose.\n*/\npub fn demo() {}\n",
            "lib.rs:4:      *&mut { Self::key(); 0 } = 1;\n",
        ),
        // ...and drops the column of `*` every line opens with.
        (
            "/**\n * ```\n * Self::key();\n * ```\n */\npub fn demo() {}\n",
            "lib.rs:3:  * Self::key();\n",
        ),
        // A doc value's `*` column goes with only the blanks before it: a list of empty examples.
        (
            "#[doc = \"  * ```\n  * Self::key();\n  * ```\"]\npub fn demo() {}\n",
            "",
        ),
        // One cfg_attr's docs are all there or all not: the marker is prose either way.
        (
            "#[cfg_attr(alt, doc = \"```text\", doc = \"example\", doc = \"```\")]\n/// Self::key();\npub fn demo() {}\n",
            "",
        ),
        // A `\\n` escape breaks a doc value's line where it stands.
        (
            "#[doc = \"```rust\n# let _ = 0;\\nSelf::key();\n```\"]\npub fn demo() {}\n",
            "lib.rs:2: # let _ = 0;\\nSelf::key();\n",
        ),
        // A first line of stars goes.
        (
            "/*!**\n * ```\n * Self::key();\n * ```\n */\npub fn demo() {}\n",
            "lib.rs:3:  * Self::key();\n",
        ),
        // So does a last line of stars.
        (
            "/**\n * ```\n * Self::key();\n * ```\n**/\npub fn demo() {}\n",
            "lib.rs:3:  * Self::key();\n",
        ),
        // The first line, unless a `*` opens it, is no part of the star column.
        (
            "/** Example\n * ```\n * Self::key();\n * ```\n */\npub fn demo() {}\n",
            "lib.rs:3:  * Self::key();\n",
        ),
        // Nor are blank lines at either end.
        (
            "/**\n\n\n * ```\n * Self::key();\n * ```\n */\npub fn demo() {}\n",
            "lib.rs:5:  * Self::key();\n",
        ),
        // A blank line deeper than the column keeps the stars...
        (
            "/**\n * ```\n * Self::key();\n     \n * ```\n */\npub fn demo() {}\n",
            "",
        ),
        // ...as does a misplaced `*`...
        (
            "/**\n  * ```\n * Self::key();\n  * ```\n */\npub fn demo() {}\n",
            "",
        ),
        // ...or an empty line.
        (
            "/**\n * ```\n\n * Self::key();\n * ```\n */\npub fn demo() {}\n",
            "",
        ),
        // A lone `*` goes.
        (
            "/**\n * Example\n *\n *     Self::key();\n */\npub fn demo() {}\n",
            "lib.rs:4:  *     Self::key();\n",
        ),
        // Of `**`, one `*` goes, which leaves a list item's code.
        (
            "/**\n **     Self::key();\n */\npub fn demo() {}\n",
            "lib.rs:2:  **     Self::key();\n",
        ),
        // An escaped newline joins two source lines in one line of a value.
        (
            "#[doc = \"```rust\nlet _ = 0; \\\n0;\nSelf::key();\n```\"]\npub fn demo() {}\n",
            "lib.rs:4: Self::key();\n",
        ),
        // A raw string has no escapes.
        (
            "#[doc = r\"```rust\nlet _ = '\\n';\nSelf::key();\n```\"]\npub fn demo() {}\n",
            "lib.rs:3: Self::key();\n",
        ),
        // Complementary predicates: one fence opens in every build, so the marker is prose.
        (
            "#[cfg_attr(alt, doc = \"```text\")]\n#[cfg_attr(not(alt), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // A `\\x0a` escape breaks a line too...
        (
            "#[doc = \"```rust\\x0a# let _ = ();\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:2: Self::key();\n",
        ),
        // ...as does `\\u{a}`...
        (
            "#[doc = \"```rust\\u{a}# let _ = ();\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:2: Self::key();\n",
        ),
        // ...and an escaped line end joins past blank lines.
        (
            "#[doc = \"```rust\nlet _ = 0; \\\n\n    0;\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:5: Self::key();\n",
        ),
        // A tab after a block quote's `>` splits a line into two text events.
        (
            "/// > ```\n/// >\tlet _a = ();\n/// >\tSelf::key();\n/// > ```\npub fn f() {}\n",
            "lib.rs:3: /// >\tSelf::key();\n",
        ),
        // A fence that opens only where an atom does not hold is read in that build.
        (
            "#[cfg_attr(not(any(alt)), doc = \"```rust\")]\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "lib.rs:2: /// Self::key();\n",
        ),
        // `all` of an atom and its negation never holds, nested `any` and all...
        (
            "#[cfg_attr(all(alt, any(not(alt), not(alt))), doc = \"```rust\")]\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "",
        ),
        // ...`any` of them always does...
        (
            "#[cfg_attr(any(alt, not(alt)), doc = \"```text\")]\n/// ```rust\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "",
        ),
        // ...and `not` takes a trailing comma.
        (
            "#[cfg_attr(alt, doc = \"```text\")]\n#[cfg_attr(not(alt,), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // A block doc's inner docs are its module's, not the next item's.
        (
            "/*! ```\n*/\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "",
        ),
        // `all` holds where each part does...
        (
            "#[cfg_attr(all(alt, beta), doc = \"```rust\")]\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "lib.rs:2: /// Self::key();\n",
        ),
        // ...`true` always...
        (
            "#[cfg_attr(true, doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // ...and `false` never.
        (
            "#[cfg_attr(not(false), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // An atom is the same however it is spelled: a raw string or name, an escape...
        (
            "#[cfg_attr(feature = \"x\", doc = \"```text\")]\n#[cfg_attr(not(feature = r\"x\"), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        (
            "#[cfg_attr(feature = \"x\", doc = \"```text\")]\n#[cfg_attr(not(feature = \"\\x78\"), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // ...and so is an operator.
        (
            "#[cfg_attr(alt, doc = \"```text\")]\n#[cfg_attr(r#not(r#alt), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // A line an escaped line end opens starts past a line of spaces or of tabs...
        (
            "#[doc = \"```rust\n\\\n \nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:4: Self::key();\n",
        ),
        (
            "#[doc = \"```rust\n\\\n\t\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:4: Self::key();\n",
        ),
        // ...and spaces, tabs and line ends only, not a U+00A0...
        (
            "#[doc = \"```rust\nlet _ = 0; \\\n\u{a0}\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:4: Self::key();\n",
        ),
        // ...an escaped `\\r` in a cfg value stays...
        (
            "#[cfg_attr(flavor = \"a\\r\\nb\", doc = \"```text\")]\n#[cfg_attr(not(flavor = \"a\\nb\"), doc = \"```text\")]\n/// ```\n/// Self::key();\n/// ```\npub fn f() {}\n",
            "lib.rs:4: /// Self::key();\n",
        ),
        // ...a raw string's line end in a cfg value is `\\n`...
        (
            "#[cfg_attr(feature = \"one\\ntwo\", doc = \"```text\")]\n#[cfg_attr(not(feature = r\"one\r\ntwo\"), doc = \"```text\")]\n/// ```\n/// Self::key();\npub fn f() {}\n",
            "",
        ),
        // An escaped newline's digits may hold `_`...
        (
            "#[doc = \"```rust\\u{0_0a}# let _ = ();\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:2: Self::key();\n",
        ),
        // ...a line may end in `\\r\\n`...
        (
            "#[doc = \"```rust\nlet _ = 0; \\\r\n\r\n    0;\r\nSelf::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:5: Self::key();\n",
        ),
        // ...and a line an escaped line end opens starts past it, the value's first too.
        (
            "/// ```rust\n#[doc = \"\\\nSelf::key();\"]\n/// ```\npub fn f() {}\n",
            "lib.rs:3: Self::key();\"]\n",
        ),
        (
            "#[doc = \"```rust\\n\\\n    Self::key();\n```\"]\npub fn f() {}\n",
            "lib.rs:2:     Self::key();\n",
        ),
    ] {
        fs::write(dir.path().join("lib.rs"), source).unwrap();
        let out = check(dir.path(), &["key-attribution", "lib.rs"]);
        let code = if expected.is_empty() { 0 } else { 1 };
        assert_eq!(out.status.code(), Some(code), "{source}: {out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected, "{source}");
    }
}

#[test]
fn a_conditional_path_keeps_the_module_it_replaces() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        ("lib.rs", "#[path = \"support/entry.rs\"]\nmod support;\n"),
        (
            "support/entry.rs",
            "#[cfg_attr(feature = \"alt\", path = \"alt.rs\")]\npub mod backend;\n#[cfg_attr(feature = \"alt\", path = \"moved\")]\nmod inline {\n    mod n;\n}\n#[path = \"gone.rs\"]\nuse std::fmt;\n#[cfg_attr(feature = \"alt\", path = \"alt.rs\")]\nmod after_use;\n#[path = \"gone.rs\"]\nfn f() {\n    #[cfg_attr(feature = \"alt\", path = \"alt.rs\")]\n    mod in_body;\n}\nmod back {\n    #![cfg_attr(feature = \"alt\", path = \"alt\")]\n    mod part;\n}\n",
        ),
        ("support/backend.rs", "fn f() { from_event_clock(); }\n"),
        ("support/alt.rs", "fn g() { from_event_clock(); }\n"),
        ("support/after_use.rs", "fn u() { from_event_clock(); }\n"),
        ("support/in_body.rs", "fn b() { from_event_clock(); }\n"),
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    // rustc loads `backend.rs` with the feature off and `alt.rs` with it on; an inline module a
    // cfg_attr may move, from outside or inside, has no one directory.
    let out = check(dir.path(), &["event-clock", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./support/entry.rs:5: a mod this check cannot read, so it refuses it:     mod n;\n\
         ./support/entry.rs:18: a mod this check cannot read, so it refuses it:     mod part;\n\
         ./support/backend.rs:1: fn f() { from_event_clock(); }\n\
         ./support/alt.rs:1: fn g() { from_event_clock(); }\n\
         ./support/after_use.rs:1: fn u() { from_event_clock(); }\n\
         ./support/in_body.rs:1: fn b() { from_event_clock(); }\n"
    );
}

#[test]
fn a_link_is_read_where_it_is_named() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        (
            "lib.rs",
            "#[path = \"a/shared.rs\"]\npub mod a;\n#[path = \"b/shared.rs\"]\npub mod b;\ninclude!(\"body.inc\");\ninclude!(\"data.rs\");\n",
        ),
        ("a/shared.rs", "pub mod child;\n"),
        ("a/child.rs", "pub const V: u8 = 1;\n"),
        ("b/child.rs", "fn f() { from_event_clock(); }\n"),
        ("body.rs", "pub const W: u8 = 1;\n"),
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    // rustc loads `b/shared.rs`'s child from `b`, and refuses nothing by extension, but the
    // check reads only a file named `.rs`.
    symlink("../a/shared.rs", dir.path().join("b/shared.rs")).unwrap();
    symlink("body.rs", dir.path().join("body.inc")).unwrap();
    fs::write(dir.path().join("data.txt"), "").unwrap();
    symlink("data.txt", dir.path().join("data.rs")).unwrap();
    let out = check(dir.path(), &["event-clock", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "lib.rs:5: an include! this check cannot read, so it refuses it: include!(\"body.inc\");\n\
         lib.rs:6: an include! this check cannot read, so it refuses it: include!(\"data.rs\");\n\
         ./b/child.rs:1: fn f() { from_event_clock(); }\n"
    );
}

#[test]
fn a_loaded_file_that_cannot_be_read_stops_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("lib.rs"),
        "#[path = \"entry.rs\"]\npub mod entry;\n",
    )
    .unwrap();
    // A link to itself fails every lookup through it, as root too.
    std::os::unix::fs::symlink("nested", dir.path().join("nested")).unwrap();
    for (entry, message) in [
        (&b"\xff"[..], "entry.rs: stream did not contain valid UTF-8"),
        (
            &b"pub mod nested;\n"[..],
            "nested/mod.rs: Too many levels of symbolic links",
        ),
    ] {
        fs::write(dir.path().join("entry.rs"), entry).unwrap();
        let out = check(dir.path(), &["event-clock", "lib.rs"]);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(message), "{stderr}");
    }
}

#[test]
fn a_file_s_name_does_not_make_it_a_crate_root() {
    // Each compiles with cargo 1.100 (`build = false` keeps `build.rs` a module).
    for (outer, module) in [
        ("lib.rs", "build"),
        ("outer/mod.rs", "main"),
        ("outer/mod.rs", "lib"),
        ("outer/tests/mod.rs", "helper"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let base = Path::new(outer).parent().unwrap();
        for (file, source) in [
            (
                "Cargo.toml".to_owned(),
                "[package]\nbuild = false\n".to_owned(),
            ),
            (outer.to_owned(), format!("pub mod {module};\n")),
            (
                base.join(format!("{module}.rs")).display().to_string(),
                "pub mod implementation {\n    #[path = \"details.rs\"]\n    pub mod details;\n}\n"
                    .to_owned(),
            ),
            (
                base.join(module)
                    .join("implementation/details.rs")
                    .display()
                    .to_string(),
                "pub const V: u8 = 1;\n".to_owned(),
            ),
        ] {
            let file = dir.path().join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, source).unwrap();
        }
        let out = check(dir.path(), &["event-clock", "."]);
        assert_eq!(out.status.code(), Some(0), "{module}: {out:?}");
    }
}

#[test]
fn a_module_the_walk_does_not_read_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.rs"), "pub mod shared;\n").unwrap();
    let real = dir.path().join("ci/fixtures/real");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("mod.rs"), "pub fn engine_event() {}\n").unwrap();
    // rustc loads `shared/mod.rs` through the link, which the walk does not follow.
    std::os::unix::fs::symlink("ci/fixtures/real", dir.path().join("shared")).unwrap();
    // Nor does it read a module an inline module's `#[path]` moves out of its reach.
    fs::write(
        dir.path().join("lib.rs"),
        "pub mod shared;\n#[path = \"ci/fixtures/moved\"]\nmod m {\n    mod inner;\n}\n",
    )
    .unwrap();
    let moved = dir.path().join("ci/fixtures/moved");
    fs::create_dir_all(&moved).unwrap();
    fs::write(moved.join("inner.rs"), "pub fn engine_event() {}\n").unwrap();
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./shared/mod.rs:1: pub fn engine_event() {}\n./ci/fixtures/moved/inner.rs:1: pub fn engine_event() {}\n"
    );
    // Nor does a name the rule exempts keep a module a link leads elsewhere.
    fs::write(
        dir.path().join("lib.rs"),
        "pub mod shared;\n#[path = \"ci/fixtures/moved\"]\nmod m {\n    mod inner;\n}\npub mod docs;\n",
    )
    .unwrap();
    let examples = dir.path().join("ci/fixtures/examples");
    fs::create_dir_all(&examples).unwrap();
    fs::write(examples.join("mod.rs"), "pub fn engine_event() {}\n").unwrap();
    std::os::unix::fs::symlink("ci/fixtures/examples", dir.path().join("docs")).unwrap();
    // Nor does a file it skips as exempt where a name the rule does not exempt leads to it.
    fs::write(
        dir.path().join("lib.rs"),
        "pub mod shared;\n#[path = \"ci/fixtures/moved\"]\nmod m {\n    mod inner;\n}\npub mod docs;\npub mod events;\n",
    )
    .unwrap();
    let events = dir.path().join("crates/ironflowx-events/src");
    fs::create_dir_all(&events).unwrap();
    fs::write(events.join("mod.rs"), "pub fn engine_event() {}\n").unwrap();
    std::os::unix::fs::symlink("crates/ironflowx-events/src", dir.path().join("events")).unwrap();
    // Nor one in a directory it prunes.
    fs::write(dir.path().join("ci/lib.rs"), "pub mod fixtures;\n").unwrap();
    fs::write(
        dir.path().join("ci/fixtures/mod.rs"),
        "pub fn engine_event() {}\n",
    )
    .unwrap();
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./ci/fixtures/mod.rs:1: pub fn engine_event() {}\n./shared/mod.rs:1: pub fn engine_event() {}\n./ci/fixtures/moved/inner.rs:1: pub fn engine_event() {}\n./docs/mod.rs:1: pub fn engine_event() {}\n./events/mod.rs:1: pub fn engine_event() {}\n"
    );
}

#[test]
fn a_module_another_crate_loads_has_no_allowance() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, source: &str| {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    };
    // Through a file another crate loads by `#[path]`, or an inline module its `#[path]` moves,
    // an exempt crate's `mod` file is compiled in the crate that loads it.
    write(
        "lib.rs",
        "#[path = \"crates/ironflowx-events/src/shared.rs\"]\npub mod shared;\n#[path = \"crates/ironflowx-events/src\"]\nmod inline {\n    mod moved;\n}\n",
    );
    write("crates/ironflowx-events/src/shared.rs", "pub mod child;\n");
    write(
        "crates/ironflowx-events/src/child.rs",
        "pub fn engine_event() {}\n",
    );
    write(
        "crates/ironflowx-events/src/moved.rs",
        "pub fn engine_event() {}\n",
    );
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./crates/ironflowx-events/src/child.rs:1: pub fn engine_event() {}\n./crates/ironflowx-events/src/moved.rs:1: pub fn engine_event() {}\n"
    );
    // A clock helper the walk reads under its allowance has none in the crate that loads it.
    write(
        "lib.rs",
        "#[path = \"crates/ironflowx-events/tests/common.rs\"]\nmod common;\n",
    );
    write("crates/ironflowx-events/tests/common.rs", "mod rules;\n");
    write(
        "crates/ironflowx-events/tests/rules.rs",
        "pub fn helper() { from_event_clock(); }\n",
    );
    let out = check(dir.path(), &["event-clock", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./crates/ironflowx-events/tests/rules.rs:1: pub fn helper() { from_event_clock(); }\n"
    );
}

#[test]
fn an_exemption_is_a_crate_s() {
    let dir = tempfile::tempdir().unwrap();
    // The engine-event rule exempts `docs` as prose: a build script's `mod docs;` is code.
    fs::write(
        dir.path().join("build.rs"),
        "mod docs;\nfn main() { docs::exercise(); }\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(
        dir.path().join("docs/mod.rs"),
        "pub fn engine_event() {}\npub fn exercise() { engine_event(); }\n",
    )
    .unwrap();
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./docs/mod.rs:1: pub fn engine_event() {}\n./docs/mod.rs:2: pub fn exercise() { engine_event(); }\n"
    );
}

#[test]
fn a_module_a_one_file_scan_does_not_read_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("crates/ironflowx/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("lib.rs"), "mod inner;\n").unwrap();
    fs::write(src.join("inner.rs"), "pub fn engine_event() {}\n").unwrap();
    // A file in place, under `crates/`, that neither the walk reads nor the rule exempts.
    let out = check(dir.path(), &["engine-event", "crates/ironflowx/src/lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "crates/ironflowx/src/inner.rs:1: pub fn engine_event() {}\n"
    );
}

#[test]
fn a_module_the_walk_reads_is_read_in_its_turn() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        ("a.rs", "mod z;\n"),
        ("m.rs", "pub fn engine_event() {}\n"),
        ("z.rs", "pub fn engine_event() {}\n"),
    ] {
        fs::write(dir.path().join(file), source).unwrap();
    }
    // `a.rs`'s `mod z;` is the walk's, so `z.rs` reports after `m.rs`, not after `a.rs`.
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./m.rs:1: pub fn engine_event() {}\n./z.rs:1: pub fn engine_event() {}\n"
    );
}

#[test]
fn a_module_spelled_past_its_crate_has_no_allowance() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [
        // An inline module's `#[path]`, and a file a `#[path]` loads, may spell a `mod` file
        // through an exempt crate with `..`: the file lies outside it, in the pruned fixtures.
        (
            "lib.rs",
            "#[path = \"crates/ironflowx-events/../../ci/fixtures\"]\nmod m {\n    mod inner;\n}\n#[path = \"crates/ironflowx-events/../../ci/fixtures/x.rs\"]\nmod x;\n",
        ),
        ("ci/fixtures/inner.rs", "pub fn engine_event() {}\n"),
        ("ci/fixtures/x.rs", "mod deep;\n"),
        ("ci/fixtures/deep.rs", "pub fn engine_event() {}\n"),
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    fs::create_dir_all(dir.path().join("crates/ironflowx-events")).unwrap();
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./crates/ironflowx-events/../../ci/fixtures/inner.rs:1: pub fn engine_event() {}\n./crates/ironflowx-events/../../ci/fixtures/deep.rs:1: pub fn engine_event() {}\n"
    );
}

#[test]
fn a_module_is_found_where_rustc_finds_it() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, source: &str| {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    };
    // A file-level `#![path]` makes a `mod` file own its directory (rustc reads `part.rs`
    // beside it, and without the attribute looks in `outer/`); a conditional one may, so both
    // count.
    write(
        "lib.rs",
        "#[path = \"ci/fixtures/entry.rs\"]\npub mod entry;\n",
    );
    write(
        "ci/fixtures/entry.rs",
        "pub mod outer;\npub mod maybe;\npub mod inl;\npub mod mac;\npub mod bom;\npub mod she;\npub mod outer2 {\n    pub const S: &str = stringify!(#![path = \"moved\"]);\n    pub mod c3;\n}\n",
    );
    write(
        "ci/fixtures/outer.rs",
        "#![path = \"moved\"]\npub mod part;\n",
    );
    write("ci/fixtures/part.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/outer/part.rs", "pub fn engine_event() {}\n");
    write(
        "ci/fixtures/maybe.rs",
        "#![cfg_attr(alt, path = \"moved\")]\npub mod half;\n",
    );
    write("ci/fixtures/half.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/maybe/half.rs", "pub fn engine_event() {}\n");
    // An inline module's `#![path]` moves that module only, not the file's directory.
    write(
        "ci/fixtures/inl.rs",
        "mod back {\n    #![path = \"b\"]\n}\npub mod x;\n",
    );
    write("ci/fixtures/x.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/inl/x.rs", "pub fn engine_event() {}\n");
    // Nor does one in a macro's input.
    write(
        "ci/fixtures/mac.rs",
        "pub const E: &str = stringify!(#![path = \"moved\"]);\npub mod y;\n",
    );
    write("ci/fixtures/y.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/mac/y.rs", "pub fn engine_event() {}\n");
    // A byte order mark or a shebang line comes before the file's own attributes.
    write(
        "ci/fixtures/bom.rs",
        "\u{feff}#![path = \"moved\"]\npub mod c1;\n",
    );
    write("ci/fixtures/c1.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/bom/c1.rs", "pub fn engine_event() {}\n");
    write(
        "ci/fixtures/she.rs",
        "#!/usr/bin/env rust-script\n#![path = \"moved\"]\npub mod c2;\n",
    );
    write("ci/fixtures/c2.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/she/c2.rs", "pub fn engine_event() {}\n");
    write("ci/fixtures/outer2/c3.rs", "pub fn engine_event() {}\n");
    // A file where a module's directory would be (`rustc main.rs` leaves `main`) holds none.
    write("main.rs", "mod helper;\nfn main() {}\n");
    write("helper.rs", "pub fn f() {}\n");
    write("main", "");
    write("helper", "");
    // rustc names a module's file by its NFC name, which this check cannot form, so a non-ASCII
    // name is refused.
    write(
        "ci/fixtures/names.rs",
        "pub mod cafe\u{301} {\n    pub mod part;\n}\npub mod caf\u{e9};\n",
    );
    let out = check(dir.path(), &["engine-event", "."]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./ci/fixtures/part.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/half.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/maybe/half.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/inl/x.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/mac/y.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/c1.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/c2.rs:1: pub fn engine_event() {}\n\
         ./ci/fixtures/outer2/c3.rs:1: pub fn engine_event() {}\n"
    );
    write(
        "lib.rs",
        "#[path = \"ci/fixtures/names.rs\"]\npub mod names;\n",
    );
    let out = check(dir.path(), &["engine-event", "lib.rs"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "./ci/fixtures/names.rs:2: a mod this check cannot read, so it refuses it:     pub mod part;\n\
         ./ci/fixtures/names.rs:4: a mod this check cannot read, so it refuses it: pub mod caf\u{e9};\n"
    );
}

#[test]
fn a_markdown_example_reports_each_line() {
    let dir = tempfile::tempdir().unwrap();
    let source = "```rust\nmod first;\nfn engine_event() {}\nmod last;\n```\n";
    fs::write(dir.path().join("guide.md"), source).unwrap();
    let out = check(dir.path(), &["engine-event", "guide.md"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "guide.md:2: mod first;\nguide.md:3: fn engine_event() {}\nguide.md:4: mod last;\n"
    );
    // rustdoc reads `rust2018` as an edition in item docs, and as an unknown tag in a Markdown
    // file it tests (`rustdoc --test guide.md`).
    fs::write(
        dir.path().join("guide.md"),
        "~~~rust2018\nfn engine_event() {}\n~~~\n",
    )
    .unwrap();
    let out = check(dir.path(), &["engine-event", "guide.md"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}
