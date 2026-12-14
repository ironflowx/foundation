//! Fixture for `ci/stable.sh`. `STABLE_FIXTURE_DIR` names an empty directory, in which a run
//! claims the lowest free number, however many run at once.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::thread::sleep;
use std::time::Duration;

#[test]
fn always_passes() {}

/// Runs 1 to 6 pass and the seventh fails. Each later run leaves `sleeper.<n>` and sleeps 30 s,
/// so only a helper that kills the runs still going ends soon, and each worker starts at most one
/// such run before the failure is known. The seventh waits up to 5 s for a sleeper before it
/// fails, so there is always one to kill, and leaves `saw_sleeper` when it sees one.
#[test]
fn fails_on_the_seventh() {
    let run = claim("run.");
    let dir = dir();
    if run > 7 {
        fs::write(format!("{dir}/sleeper.{run}"), "").unwrap();
        sleep(Duration::from_secs(30));
    }
    if run == 7 {
        for _ in 0..500 {
            let mut names = fs::read_dir(&dir).unwrap();
            if names.any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("sleeper.")
            }) {
                fs::write(format!("{dir}/saw_sleeper"), "").unwrap();
                break;
            }
            sleep(Duration::from_millis(10));
        }
    }
    assert_ne!(run, 7, "the seventh run fails");
}

/// Each run holds `live.<pid>` for a second, then claims `done.<n>`; one that finds another
/// run's `live` file as it ends leaves `overlapped`. Runs one after another never do.
#[test]
fn overlaps() {
    let dir = dir();
    let live = format!("live.{}", std::process::id());
    fs::write(format!("{dir}/{live}"), "").unwrap();
    sleep(Duration::from_secs(1));
    let others = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("live.") && *name != live)
        .count();
    if others > 0 {
        fs::write(format!("{dir}/overlapped"), "").unwrap();
    }
    claim("done.");
    fs::remove_file(format!("{dir}/{live}")).unwrap();
}

/// Unless `STABLE_BLOCK_TMP` is set, does nothing. When it is, makes `2.out` in the helper's
/// `stable.*` directory under it a directory, so the second run cannot open its output file.
#[test]
fn blocks_second_output() {
    let Ok(tmp) = std::env::var("STABLE_BLOCK_TMP") else {
        return;
    };
    let stable = fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("stable.")
        })
        .expect("the helper's stable.* directory");
    match fs::create_dir(stable.join("2.out")) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => panic!("2.out: {e}"),
        _ => {}
    }
}

fn dir() -> String {
    std::env::var("STABLE_FIXTURE_DIR").expect("STABLE_FIXTURE_DIR names a directory")
}

/// Creates `<prefix><n>` for the lowest `n` from 1 that no run has taken, and returns `n`.
fn claim(prefix: &str) -> u32 {
    let dir = dir();
    let mut run = 1;
    loop {
        let path = format!("{dir}/{prefix}{run}");
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return run,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => run += 1,
            Err(e) => panic!("{path}: {e}"),
        }
    }
}

/// Built only with the feature `extra`, so a run without `FEATURES=extra` runs no test.
#[cfg(feature = "extra")]
#[test]
fn passes_with_the_feature() {}
