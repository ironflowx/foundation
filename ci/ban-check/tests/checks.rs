use std::{fs, process::Command};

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
    // Root can read mode 000. Run the checker as an unprivileged reader in that case.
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
fn key_check_matches_tokens_across_comments_and_skips_docs() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("who.rs"), "/// ```\n/// Self::key()\n/// ```\nSelf:: /* nested /* : */ */ r#key();\nSelf::keyhole();\nlet _ = r##\"Self::key\"##;").unwrap();
    let out = check(dir.path(), &["key-attribution", "who.rs"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "who.rs:4: Self:: /* nested /* : */ */ r#key();\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn full_disk_fails_the_check() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("test.rs"), "engine_event()").unwrap();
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
