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
    let source = "/// Keys are attributed with [`SubmitAs::key`].\n#[doc = include_str!(\"guide.md\")]\nfn a() {}\n#[cfg_attr(docsrs, doc = concat!(\"x\"))]\nfn b() {}\n#[doc = \"read\"]\nfn c() {}";
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "lib.rs:2: a doc value this check cannot read, so it refuses it: #[doc = include_str!(\"guide.md\")]\n\
             lib.rs:4: a doc value this check cannot read, so it refuses it: #[cfg_attr(docsrs, doc = concat!(\"x\"))]\n",
            "{rule}"
        );
    }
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
"#;
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    // The walk reads `cases.rs` and `nested/cases.rs`, not `hidden/.rs`, which has no extension.
    for file in ["cases.rs", "nested/cases.rs", "hidden/.rs"] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "fn included() {}\n").unwrap();
    }
    let refused = [2, 3, 6, 8, 9, 11, 13, 14, 15, 16, 17, 18, 19];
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
        let expected = [1, 3, 4, 8, 9, 12].map(message).concat();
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
    ] {
        let file = dir.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let source = "#[cfg(feature = \"off\")]\ninclude!(\"../../ironflowx-authz/src/helpers.rs\");\ninclude!(\"../target/gen.rs\");\ninclude!(\"sibling.rs\");\n#[path = \"../../ironflowx-authz/src/clean.rs\"]\nmod clean;\n#[path = \"../../ironflowx-authz/src/helpers.rs\"]\nmod again;\ninclude!(\"../../ironflowx-authz/src/folder.rs\");\n";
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
         crates/ironflowx-doors/src/../../ironflowx-authz/src/helpers.rs:1: fn h(id: KeyId) { SubmitAs::key(id); }\n"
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
fn an_include_in_a_doc_example_counts() {
    let dir = tempfile::tempdir().unwrap();
    let source = "/// Mentions `include!(\"cases.inc\")` in prose.\n/// ```\n/// include!(\"cases.inc\");\n/// ```\nfn a() {}\n";
    fs::write(dir.path().join("lib.rs"), source).unwrap();
    for rule in ["key-attribution", "engine-event", "engine-attribution"] {
        let out = check(dir.path(), &[rule, "lib.rs"]);
        assert_eq!(out.status.code(), Some(1), "{rule}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "lib.rs:3: /// include!(\"cases.inc\");\n",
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
