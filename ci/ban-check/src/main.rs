use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

mod config;
mod rust;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    Clock,
    Key,
    Digest,
    Engine,
    Maker,
}

impl Rule {
    fn exempt(self, path: &Path) -> bool {
        let crates = Path::new("crates");
        match self {
            Self::Clock => {
                path.starts_with(crates.join("ironflowx-cell"))
                    || path == crates.join("ironflowx-core/src/time.rs")
            }
            Self::Key => {
                path.starts_with(crates.join("ironflowx-authz"))
                    || path == crates.join("ironflowx-core/src/who.rs")
            }
            Self::Maker => path.starts_with(crates.join("ironflowx-operations")),
            Self::Digest => {
                path.starts_with(crates.join("ironflowx-store"))
                    || path == crates.join("ironflowx-authz/src/digest.rs")
            }
            Self::Engine => [
                "crates/ironflowx-events",
                "crates/ironflowx-execution",
                "docs",
                "CHANGELOG.md",
                "ci/README.md",
            ]
            .iter()
            .any(|p| path.starts_with(p)),
        }
    }

    /// Whether the rule reads doc examples, which clippy does not lint.
    fn reads_docs(self) -> bool {
        matches!(self, Self::Key | Self::Engine | Self::Maker)
    }

    fn scans(self, path: &Path) -> bool {
        let ext = path.extension().and_then(|s| s.to_str());
        // For the maker rule a Markdown file is an example only where a doc attribute includes
        // it, which it refuses as a value it cannot read, or where rustdoc tests it by hand,
        // which nothing here does (ci/no-engine-attribution.sh's header), so it reads only Rust.
        ext == Some("rs") || (self == Self::Engine && ext == Some("md"))
    }
}

fn read(path: &Path) -> Result<String> {
    if !path.is_file() {
        return Err(format!("{}: expected a readable regular file", path.display()).into());
    }
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

struct Scan {
    rule: Rule,
    cwd: PathBuf,
    // The working directory as the roots are spelled from it, which `cwd` canonicalizes.
    root: PathBuf,
    // Each file read as loaded: the file, the directory it is reached in (a link elsewhere loads
    // its `mod` files there), and the name its `mod` files sit under.
    visited: HashSet<(PathBuf, PathBuf, Option<String>)>,
    // Each file the walk reads, as spelled from its root, made absolute; a path's `.`s count
    // for nothing in its comparison.
    walked: HashSet<PathBuf>,
    // Each finding printed, by file, so a file read twice reports it once.
    printed: HashSet<(PathBuf, usize, String)>,
    // The report, written once the scan is complete.
    report: String,
}

fn scan(rule: Rule, roots: &[PathBuf], output: &mut impl Write) -> Result<bool> {
    let cwd = env::current_dir()?;
    let mut files = Vec::new();
    for root in roots {
        let entries = WalkDir::new(root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                let path = e.path().strip_prefix(&cwd).unwrap_or(e.path());
                let path = path.strip_prefix(".").unwrap_or(path);
                !(rule.exempt(path)
                    || e.file_name() == ".git"
                    || e.file_name() == "target"
                    || (rule.reads_docs() && e.depth() > 0 && path == Path::new("ci/fixtures")))
            });
        for entry in entries {
            let path = entry?.into_path();
            if rule.scans(&path) {
                files.push(path);
            }
        }
    }
    let mut scan = Scan {
        rule,
        cwd: cwd.canonicalize()?,
        walked: files.iter().map(|f| cwd.join(f)).collect(),
        root: cwd,
        visited: HashSet::new(),
        printed: HashSet::new(),
        report: String::new(),
    };
    let mut failed = false;
    for path in &files {
        failed |= scan.check(path, None)?;
    }
    output.write_all(scan.report.as_bytes())?;
    Ok(failed)
}

/// The canonical path of a file a load names, `None` when the walk cannot read it there (not
/// `.rs` as named or where a link leads, or under `target` or `.git`).
fn readable(path: &Path) -> Option<PathBuf> {
    if path.extension().is_none_or(|e| e != "rs") {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    let skipped = canonical
        .components()
        .any(|c| c.as_os_str() == "target" || c.as_os_str() == ".git");
    (canonical.is_file() && canonical.extension().is_some_and(|e| e == "rs") && !skipped)
        .then_some(canonical)
}

/// A path without its `.` components, as the walk and a load may each spell it.
fn lexical(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| *c != Component::CurDir)
        .collect()
}

/// The directory, and the name `mod` files sit under, inside the inline modules `frames` of a
/// file in `dir` whose `mod` files sit under `relative`.
fn inline_dir(
    dir: &Path,
    relative: Option<String>,
    frames: &[rust::Frame],
) -> Option<(PathBuf, Option<String>)> {
    let mut dir = dir.to_owned();
    let mut relative = relative;
    for frame in frames {
        match frame {
            rust::Frame::Dir(path) => {
                dir.push(path);
                relative = None;
            }
            rust::Frame::Name(name) => {
                dir.extend(relative.take());
                dir.push(name);
            }
            rust::Frame::Unknown => return None,
        }
    }
    Some((dir, relative))
}

/// The files a load may name, from a file in `dir` read with each of `relatives`, each with the
/// name its own `mod` files then sit under: `None` where an inline module's directory is unknown.
/// As rustc, a file loaded by `include!` or `#[path]` owns its directory, as a `mod.rs` does.
fn candidates(
    load: &rust::Loaded,
    file: &str,
    dir: &Path,
    relatives: &[Option<String>],
) -> Option<Vec<(PathBuf, Option<String>)>> {
    let mut found = Vec::new();
    for relative in relatives {
        let (inline, relative) = inline_dir(dir, relative.clone(), &load.frames)?;
        match load.load {
            rust::Load::Include => found.push((dir.join(file), None)),
            rust::Load::Path => found.push((inline.join(file), None)),
            rust::Load::Module => {
                let base = inline.join(relative.unwrap_or_default());
                found.push((base.join(format!("{file}.rs")), Some(file.to_owned())));
                found.push((base.join(file).join("mod.rs"), None));
            }
        }
    }
    Some(found)
}

impl Scan {
    /// Checks one file, as the walk reads it (`loaded` is `None`) or as another file loads it,
    /// with the name its `mod` files sit under, and then each file it loads under this rule,
    /// since it is compiled where the file that loads it is. A loaded file has no path allowance:
    /// that is for its own crate.
    fn check(&mut self, path: &Path, loaded: Option<Option<String>>) -> Result<bool> {
        let rule = self.rule;
        let source = read(path)?;
        let canonical = path.canonicalize()?;
        // A bare file name's parent is empty, which names no directory.
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let Some(relative) = &loaded
            && !self
                .visited
                .insert((canonical.clone(), dir.canonicalize()?, relative.clone()))
        {
            return Ok(false);
        }
        let rust::Matches {
            mut lines,
            values,
            heads,
        } = rust::matches(rule, path, &source);
        let rust_file = path.extension().is_some_and(|e| e == "rs");
        // The walk cannot tell a file's module, whatever its name or place: it may own its
        // directory, as a crate root, a `mod.rs` or a `#[path]` file does, or be loaded by `mod`,
        // its `mod` files then sitting under its name. Both count.
        let (loads, owns) = if rust_file {
            rust::loads(&source)
        } else {
            (Vec::new(), None)
        };
        let mut relatives = loaded.clone().map_or_else(
            || {
                let stem = path.file_stem().and_then(|s| s.to_str());
                vec![None, stem.map(str::to_owned)]
            },
            |relative| vec![relative],
        );
        // A file-level `#![path]` makes a file own its directory, as rustc reads it; in some
        // builds only, both readings count.
        match owns {
            Some(true) => relatives = vec![None],
            Some(false) => relatives.insert(0, None),
            None => {}
        }
        // A loaded file passes where it is a Rust file the walk could read, and is checked after
        // this one; anything else is refused. A walked file's `mod` file the walk reads is its, in
        // its own crate; one an inline module's `#[path]` moves, or a loaded file's, may be in
        // another crate's tree, which compiles it without that crate's exemption or allowance.
        let mut refused = Vec::new();
        let mut next = Vec::new();
        for load in loads {
            let natural = load
                .frames
                .iter()
                .all(|f| matches!(f, rust::Frame::Name(_)));
            let walked = loaded.is_none() && load.load == rust::Load::Module && natural;
            let what = match load.load {
                rust::Load::Include => "an include!",
                rust::Load::Path => "a #[path]",
                rust::Load::Module => "a mod",
            };
            let Some(candidates) = load
                .file
                .as_deref()
                .and_then(|file| candidates(&load, file, dir, &relatives))
            else {
                refused.push((load.line, what));
                continue;
            };
            let mut found = false;
            let mut unreadable = false;
            for (path, relative) in candidates {
                // A lookup that fails is an incomplete scan, not a missing file; a file where a
                // directory would be holds no module.
                match path.try_exists() {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) if e.kind() == io::ErrorKind::NotADirectory => continue,
                    Err(e) => return Err(format!("{}: {e}", path.display()).into()),
                }
                found = true;
                // A walked file's `mod` file the walk reads, or skips as its own crate's exempt
                // file where it lies, by no link, is the walk's; one past a directory link, or in
                // a directory the walk prunes (the fixtures), is loaded. An exemption outside
                // `crates/` (`docs`) is for prose, not a crate's code; one inside a crate's
                // directory, whose name has a `-`, no `mod` name reaches from another crate.
                let spelled = self.root.join(&path);
                let Some(canonical) = readable(&path) else {
                    unreadable = true;
                    continue;
                };
                let real = canonical.strip_prefix(&self.cwd).unwrap_or(&canonical);
                let exempt = spelled
                    .strip_prefix(&self.root)
                    .is_ok_and(|spelled| spelled == real && rule.exempt(real))
                    && real.starts_with("crates");
                if walked && (exempt || self.walked.contains(&spelled)) {
                    continue;
                }
                next.push((path, relative));
            }
            // A missing `mod` file is one no build compiles.
            if unreadable || (!found && load.load != rust::Load::Module) {
                refused.push((load.line, what));
            }
        }
        // Fail closed: what the check cannot read, a doc value, an attribute a macro fills in or a
        // file it cannot load, may hold the banned call.
        let mut findings = Vec::new();
        let mut refuse = |line: usize, what: &str| {
            let text = source.lines().nth(line - 1).unwrap_or_default();
            findings.push((
                line,
                format!("{what} this check cannot read, so it refuses it: {text}"),
            ));
        };
        if rule.reads_docs() {
            for line in values {
                refuse(line, "a doc value");
            }
            for line in heads {
                refuse(line, "docs a macro variable or repetition follows, which");
            }
            if rust_file {
                for line in rust::macro_attributes(&source) {
                    refuse(line, "an attribute a macro fills in, which");
                }
            }
        }
        for (line, what) in refused {
            refuse(line, what);
        }
        // An allowance is for a file the walk reads where it lies, by no link: as spelled and as
        // its link leads, its path is the one allowed.
        let spelled = path.strip_prefix(&self.cwd).unwrap_or(path);
        let spelled = lexical(spelled);
        let real = canonical.strip_prefix(&self.cwd).unwrap_or(&canonical);
        let relative = (spelled == real).then_some(real);
        let walked = loaded.is_none();
        let mut failed = false;
        // Core's who.rs may name the engine's maker once in its docs, and use it in no code.
        if walked
            && rule == Rule::Maker
            && relative == Some(Path::new("crates/ironflowx-core/src/who.rs"))
        {
            let code = rust::code(rule, &source);
            if code.is_empty() && lines.len() > 1 {
                let text = format!("{} uses in its docs, beyond its one", lines.len());
                failed |= self.print(path, &canonical, None, text);
            }
            lines = code;
        }
        let capped = walked
            && rule == Rule::Clock
            && [
                "crates/ironflowx-events/tests/rules.rs",
                "crates/ironflowx-execution/tests/rules.rs",
            ]
            .iter()
            .any(|p| relative == Some(Path::new(p)));
        if capped {
            if lines.len() > 1 {
                let text = format!("{} uses, beyond its one helper", lines.len());
                failed |= self.print(path, &canonical, None, text);
            }
        } else {
            // Keep the original source line in diagnostics, including for doctests.
            let mut hits = lines.into_iter().peekable();
            for (index, text) in source.lines().enumerate() {
                let line = index + 1;
                if hits.next_if_eq(&line).is_some() {
                    findings.push((line, text.to_owned()));
                    while hits.next_if_eq(&line).is_some() {}
                }
            }
        }
        // In line order; a refusal before a match on the same line.
        findings.sort_by_key(|(line, _)| *line);
        for (line, text) in findings {
            failed |= self.print(path, &canonical, Some(line), text);
        }
        for (path, relative) in next {
            failed |= self.check(&path, Some(relative))?;
        }
        Ok(failed)
    }

    /// Reports a finding unless this file reported it before; whether it did.
    fn print(&mut self, path: &Path, canonical: &Path, line: Option<usize>, text: String) -> bool {
        let at = line.map_or_else(String::new, |line| format!(":{line}"));
        let entry = format!("{}{at}: {text}\n", path.display());
        let fresh = self
            .printed
            .insert((canonical.to_owned(), line.unwrap_or(0), text));
        if fresh {
            self.report.push_str(&entry);
        }
        fresh
    }
}

fn run() -> Result<bool> {
    let mut args = env::args_os().skip(1);
    let rule = args.next().ok_or("missing check name")?;
    let roots: Vec<_> = args.map(PathBuf::from).collect();
    if roots.is_empty() {
        return Err("missing input path".into());
    }
    let mut output = io::BufWriter::new(io::stdout().lock());
    let failed = if rule == "clippy" {
        let [root] = roots.as_slice() else {
            return Err("expected one repository root".into());
        };
        config::check(root, &mut output)?
    } else {
        let rule = match rule.to_str() {
            Some("event-clock") => Rule::Clock,
            Some("key-attribution") => Rule::Key,
            Some("digest-codec") => Rule::Digest,
            Some("engine-event") => Rule::Engine,
            Some("engine-attribution") => Rule::Maker,
            _ => return Err("unknown check".into()),
        };
        scan(rule, &roots, &mut output)?
    };
    output.flush()?;
    Ok(failed)
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(failed) => u8::from(failed).into(),
        Err(err) => {
            let _ = writeln!(io::stderr(), "ban-check: {err}");
            2.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose first write fails and whose later ones succeed, so no later flush reports
    /// the failure.
    struct FailsOnce(bool);

    impl Write for FailsOnce {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                Ok(buf.len())
            } else {
                Err(io::Error::other("one failed write"))
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_fails_the_scan_though_later_ones_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lib.rs");
        fs::write(&file, "fn engine_event() {}\n").unwrap();
        let result = scan(Rule::Engine, &[file], &mut FailsOnce(false));
        assert_eq!(result.unwrap_err().to_string(), "one failed write");
    }
}
