use super::{Result, read};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use toml::{Table, Value};
use walkdir::WalkDir;

const KEY: &str = "ironflowx_core::SubmitAs::key";
const ENGINE: &str = "ironflowx_events::engine_event";
const BANS: &[(&str, &str)] = &[
    (
        "ironflowx_core::SequencedTime::from_event_clock",
        "ironflowx-cell",
    ),
    (KEY, "ironflowx-authz"),
    ("ironflowx_authz::Grant::submit_as", "ironflowx-operations"),
    ("ironflowx_core::SubmitAs::engine", "ironflowx-operations"),
    ("ironflowx_authz::KeyDigest::to_stored", "ironflowx-store"),
    ("ironflowx_authz::KeyDigest::from_stored", "ironflowx-store"),
    (ENGINE, "ironflowx-execution"),
];

fn method(entry: &Value) -> Option<&str> {
    entry.as_str().or_else(|| entry.get("path")?.as_str())
}

fn same_copy(core: &Table, copy: &Table, except: &str) -> bool {
    let mut expected = core.clone();
    let mut actual = copy.clone();
    for key in [
        "disallowed-methods",
        "disallowed-types",
        "disallowed-macros",
    ] {
        let Some(Value::Array(mut entries)) = expected.get(key).cloned() else {
            continue;
        };
        let Some(Value::Array(mut other)) = actual.remove(key) else {
            return false;
        };
        expected.remove(key);
        if key == "disallowed-methods"
            && !other.iter().any(|v| method(v) == Some(except))
            && let Some(index) = entries.iter().position(|v| method(v) == Some(except))
        {
            entries.swap_remove(index);
        }
        for entry in entries {
            let Some(index) = other.iter().position(|v| v == &entry) else {
                return false;
            };
            other.swap_remove(index);
        }
        if !other.is_empty() {
            return false;
        }
    }
    actual == expected
}

fn configs(dir: &Path) -> Result<Vec<(PathBuf, Table)>> {
    let mut found = Vec::new();
    for name in ["clippy.toml", ".clippy.toml"] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            result => {
                result?;
            }
        }
        let table = read(&path)?
            .parse::<Table>()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        found.push((path, table));
    }
    Ok(found)
}

pub(super) fn check(root: &Path, out: &mut impl Write) -> Result<bool> {
    let crates = root.join("crates");
    let mut files = configs(root)?;
    if files.is_empty() {
        return Err(format!("{}: missing root Clippy config", root.display()).into());
    }
    // Every config below the root: a crate's, a standalone example's or CI tool's (each replaces
    // the root's), or a directory's that its members without one inherit. The fixtures are exempt.
    let fixtures = root.join("ci/fixtures");
    let dirs = WalkDir::new(root)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            e.file_name() != ".git" && e.file_name() != "target" && e.path() != fixtures
        });
    for entry in dirs {
        let entry = entry?;
        if entry.file_type().is_dir() {
            files.extend(configs(entry.path())?);
        }
    }
    let mut failed = false;
    // A crate exempt from a ban that has no config of its own inherits the ban.
    for &(ban, exempt) in BANS {
        let dir = crates.join(exempt);
        if dir.is_dir() && !files.iter().any(|(path, _)| path.parent() == Some(&dir)) {
            writeln!(
                out,
                "{}: no Clippy config, so it inherits the {ban} ban",
                dir.display()
            )?;
            failed = true;
        }
    }
    for (path, table) in &files {
        let crate_dir = path.parent().unwrap();
        let methods = table.get("disallowed-methods").and_then(Value::as_array);
        for &(ban, exempt) in BANS {
            let carried =
                methods.is_some_and(|entries| entries.iter().any(|v| method(v) == Some(ban)));
            if crate_dir == crates.join(exempt) && carried {
                // The one crate that may call it: a copied ban would refuse its own caller.
                writeln!(
                    out,
                    "{}: carries the {ban} ban it is exempt from",
                    path.display()
                )?;
                failed = true;
            } else if crate_dir != crates.join(exempt) && !carried {
                writeln!(out, "{}: missing the {ban} ban", path.display())?;
                failed = true;
            }
        }
        let except = if crate_dir == crates.join("ironflowx-authz") {
            KEY
        } else if crate_dir == crates.join("ironflowx-execution") {
            ENGINE
        } else {
            continue;
        };
        for (core_path, core) in &files {
            if core_path.parent() == Some(&crates.join("ironflowx-core"))
                && !same_copy(core, table, except)
            {
                writeln!(
                    out,
                    "{}: its bans differ from {}'s, beyond {except}",
                    path.display(),
                    core_path.display()
                )?;
                failed = true;
            }
        }
    }
    Ok(failed)
}
