//! The search for a key's secret in text and in files (TEN-3). `secrets.rs` tests it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// The 256 bits a key's secret part encodes.
fn bits(secret: &str) -> Vec<u8> {
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut held, mut held_bits, mut out) = (0u32, 0, Vec::new());
    for c in secret.chars() {
        let six = alphabet.find(c).expect("base64url");
        held = held << 6 | u32::try_from(six).unwrap();
        held_bits += 6;
        if held_bits >= 8 {
            held_bits -= 8;
            out.push((held >> held_bits & 0xff) as u8);
        }
    }
    out
}

/// Bytes as a string `str::contains` searches: each byte the character of that number.
pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

/// `bytes` in base64, but for what does not fill a group of 3.
fn base64(bytes: &[u8]) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let groups = bytes.as_chunks::<3>().0.iter();
    let held = groups.map(|g| u32::from(g[0]) << 16 | u32::from(g[1]) << 8 | u32::from(g[2]));
    held.flat_map(|g| [18, 12, 6, 0].map(|at| char::from(alphabet[(g >> at & 63) as usize])))
        .collect()
}

/// The halves of a key's secret: of its text, and of the 256 bits that encodes. Half of it is
/// enough to matter.
fn halves(key: &str) -> [Vec<u8>; 4] {
    let (text, bits) = (&key.as_bytes()[41..], bits(&key[41..]));
    let (a, b) = text.split_at(21);
    let (c, d) = bits.split_at(16);
    [a, b, c, d].map(<[u8]>::to_vec)
}

/// What gives a secret away in `text`: half of one of `keys`, or the start of any key's text. A
/// half as it is, in either base64 alphabet, as a list of numbers, decimal or hex, as a run of hex
/// digits, whatever the case, the spaces and the `0x` between them, or as `escape_ascii` writes
/// it: what one usual call to std's formatting gives; or within base64 of any text that holds it,
/// such as a header, where the groups of 3 it fills are enough: from 12 bytes, fewer than a half,
/// which is stricter and harmless. In no other form: not with a `char` for each byte, unless in a
/// path, nor as hex with anything else between. It can miss base64 that is wrapped into shorter
/// lines (of 16 characters, say), and base64 of base64.
pub fn leak<'a>(text: &str, keys: impl IntoIterator<Item = &'a str>) -> Option<&'static str> {
    let list: String = text.split_whitespace().collect();
    let list = list.to_lowercase().replace("0x", "");
    let run = list.replace(',', "");
    let standard = text.replace('-', "+").replace('_', "/");
    for key in keys {
        for half in halves(key) {
            let as_is = latin1(&half);
            let each = |f: fn(&u8) -> String| half.iter().map(f).collect::<Vec<_>>();
            let in_base64 = as_is.replace('-', "+").replace('_', "/");
            if text.contains(&as_is) || text.contains(&in_base64) {
                return Some("a secret's text");
            }
            // Wherever its groups of 3 begin.
            if (0..3).any(|at| standard.contains(&base64(&half[at..]))) {
                return Some("a secret in base64");
            }
            if list.contains(&each(|b| format!("{b}")).join(","))
                || list.contains(&each(|b| format!("{b:x}")).join(","))
            {
                return Some("a secret as a list");
            }
            if run.contains(&each(|b| format!("{b:02x}")).concat()) {
                return Some("a secret in hex");
            }
            if text.contains(&half.escape_ascii().to_string()) {
                return Some("a secret, escaped");
            }
        }
    }
    // The key format a hint names goes on with `<`.
    let mut starts = text.match_indices("ixk_");
    let start = starts.find(|(at, _)| text[at + 4..].starts_with(|c: char| c.is_ascii_hexdigit()));
    start.map(|_| "a key's text")
}

/// As [`leak`], in a file's or directory's path or in a file's bytes.
pub fn leak_in<'a>(
    (path, bytes): &(PathBuf, String),
    keys: impl IntoIterator<Item = &'a str>,
) -> Option<&'static str> {
    leak(&format!("{}\n{bytes}", path_text(path)), keys)
}

/// A path as [`leak_in`] searches it: as text, and as its bytes, each byte the character of that
/// number.
fn path_text(path: &Path) -> String {
    let raw = latin1(path.as_os_str().as_encoded_bytes());
    format!("{}\n{raw}", path.display())
}

/// How long [`files`] gives `cp` to copy a directory: over 30 times the longest of 6,512 copies of
/// TEN-3 data directories timed on a Mac under load, 1.8 s. They were the copies of this crate's
/// `secrets` test, 400 runs 20 at once, and of ironflowx/ironflow's suite, run at the same time.
pub const COPY_BOUND: Duration = Duration::from_secs(60);

/// Every file and directory under `root`, by its path there. A regular file is listed with its
/// bytes. A link is listed with its target, in the two forms in which [`leak_in`] searches a path.
/// A directory, or a file of another kind, is listed with no bytes. A FIFO is such a file: `cp -R`
/// copies it as a FIFO, and a read of it would wait for a writer.
///
/// A link is not followed: nothing is read or listed through it. A read through a link would open
/// the original file, in this process. A target in `root` is listed at its own path, and a target
/// out of `root` is not in the directory. Copied by another process, which follows `root` itself if
/// it is a link, so no path in the copy goes through a link: closing a file that this process
/// opened would drop the locks SQLite holds on it here. The copy has [`COPY_BOUND`].
pub fn files(root: &Path) -> Vec<(PathBuf, String)> {
    files_within(root, COPY_BOUND)
}

/// As [`files`], with `bound` for the copy.
pub fn files_within(root: &Path, bound: Duration) -> Vec<(PathBuf, String)> {
    files_timed(root, bound, Instant::now, std::thread::sleep)
}

/// As [`files_within`], with `now` as the copy's clock and `sleep` as its sleep: the copy reads
/// `now` once as it starts `cp`, and once before each look at `cp`, and it calls `sleep` between
/// two looks. A test gives it a clock of its own to choose at which look the copy is past `bound`,
/// and a sleep of its own to see how long the copy asks to sleep.
pub fn files_timed(
    root: &Path,
    bound: Duration,
    now: impl FnMut() -> Instant,
    sleep: impl FnMut(Duration),
) -> Vec<(PathBuf, String)> {
    let copy = tempfile::tempdir().unwrap();
    let copied = copy.path().join("root");
    copy_within(root, &copied, bound, now, sleep);
    let (mut out, mut stack) = (Vec::new(), vec![copied.clone()]);
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let mut bytes = String::new();
            // Of the entry itself: a link is not followed.
            let kind = std::fs::symlink_metadata(&path).unwrap();
            if kind.is_dir() {
                stack.push(path.clone());
            } else if kind.is_file() {
                bytes = latin1(&std::fs::read(&path).unwrap());
            } else if kind.is_symlink() {
                bytes = path_text(&std::fs::read_link(&path).unwrap());
            }
            out.push((path.strip_prefix(&copied).unwrap().to_owned(), bytes));
        }
    }
    out
}

/// Copies `root` to `to` with `cp -R -H --`: `cp` follows `root` if it is a link, and copies each
/// link in it as a link. `--` ends the options, so a `root` that starts with `-` is a path. It
/// fails if `cp` fails. It looks at `cp` each 10 ms: it gives `sleep` 10 ms between two looks. If
/// `cp` is still running at the first look at or after `bound`, by `now`, it drops its
/// [`Copying`], which kills `cp` and tries to reap it, and fails with a message that names `root`
/// and `bound`. A `cp` that ended before that look, after
/// `bound` or not, is not killed: its copy is complete, and is used. From its start, `cp` is in a
/// [`Copying`], which also does so when a look at `cp` fails. `cp` gets this process's stdio, so
/// its start opens no pipe: on macOS, std makes a pipe and only then sets close-on-exec on its
/// ends, so a child that another thread starts in between would hold them.
fn copy_within(
    root: &Path,
    to: &Path,
    bound: Duration,
    mut now: impl FnMut() -> Instant,
    mut sleep: impl FnMut(Duration),
) {
    let started = now();
    let cp = Command::new("cp")
        .arg("-R")
        .arg("-H")
        .arg("--")
        .arg(root)
        .arg(to)
        .spawn();
    let mut cp = Copying(cp.unwrap());
    loop {
        // Read before the look at `cp`: a `cp` is killed only when it was seen running past
        // `bound`. No sum of an `Instant` and `bound`, so a bound up to `Duration::MAX` works.
        let late = now().saturating_duration_since(started) >= bound;
        if let Some(status) = cp.0.try_wait().unwrap() {
            assert!(status.success(), "cp -R -H -- {}: {status}", root.display());
            return;
        }
        if late {
            // The drop kills `cp` and tries to reap it.
            drop(cp);
            let root = root.display();
            panic!("the copy of {root} did not end within {bound:?}");
        }
        sleep(Duration::from_millis(10));
    }
}

/// How long the drop of a [`Copying`] waits for the `cp` that it killed to end. A killed `cp`
/// usually ends at once, and the rest is the margin for a loaded machine. A `cp` that waits in the
/// kernel, as on a file system that does not answer, can live on after the kill.
const REAP_BOUND: Duration = Duration::from_secs(10);

/// The `cp` of [`copy_within`]. Its drop, also in a panic, kills the `cp` if it is not reaped, then
/// looks at it each 10 ms, for at most [`REAP_BOUND`], until a look reaps it: a look that fails is
/// tried again. A `cp` that no look reaps within the bound (after a kill that failed or that did
/// not end it in time, or looks that keep failing) is left, and the drop writes that to stderr, as
/// it writes a kill that fails. The drop does not panic: a panic in a drop while a panic unwinds
/// stops the whole process.
struct Copying(Child);

impl Drop for Copying {
    fn drop(&mut self) {
        let cp = &mut self.0;
        // A reaped `cp` gives its status again, and gets no signal.
        if let Ok(Some(_)) = cp.try_wait() {
            return;
        }
        if let Err(error) = cp.kill() {
            let _ = writeln!(std::io::stderr(), "the kill of cp {}: {error}", cp.id());
        }
        let started = Instant::now();
        loop {
            let looked = cp.try_wait();
            if let Ok(Some(_)) = looked {
                return;
            }
            if started.elapsed() >= REAP_BOUND {
                let id = cp.id();
                let _ = writeln!(
                    std::io::stderr(),
                    "cp {id} was not reaped within {REAP_BOUND:?}: {looked:?}"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
