use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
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

fn scan(rule: Rule, roots: &[PathBuf], output: &mut impl Write) -> Result<bool> {
    let cwd = env::current_dir()?;
    let mut failed = false;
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
    // An included file passes only where the walk reads it under the same rule.
    let walked: HashSet<_> = files.iter().filter_map(|p| p.canonicalize().ok()).collect();
    for path in &files {
        let path = path.as_path();
        let source = read(path)?;
        let (mut lines, unreadable) = rust::matches(rule, path, &source)?;
        let rust_file = path.extension().is_some_and(|e| e == "rs");
        let dir = path.parent().unwrap_or(Path::new("."));
        let unread_includes = rust::includes(&source)
            .into_iter()
            .filter(|(_, file)| {
                !file
                    .as_ref()
                    .and_then(|f| dir.join(f).canonicalize().ok())
                    .is_some_and(|f| walked.contains(&f))
            })
            .map(|(line, _)| line)
            .collect();
        // Fail closed: what the check cannot read, a doc value, an attribute a macro fills in
        // or an included file the walk does not read, may hold the banned call.
        let refusals = [
            (rule.reads_docs(), unreadable, "a doc value"),
            (
                rule.reads_docs() && rust_file,
                rust::macro_attributes(&source),
                "an attribute a macro fills in, which",
            ),
            (rust_file, unread_includes, "an include!"),
        ];
        let mut findings = Vec::new();
        for (applies, refused, what) in refusals {
            for line in refused.into_iter().filter(|_| applies) {
                let text = source.lines().nth(line - 1).unwrap_or_default();
                findings.push((
                    line,
                    format!("{what} this check cannot read, so it refuses it: {text}"),
                ));
            }
        }
        let relative = path.strip_prefix(&cwd).unwrap_or(path);
        let relative = relative.strip_prefix(".").unwrap_or(relative);
        // Core's who.rs may name the engine's maker once in its docs, and use it in no code.
        if rule == Rule::Maker && relative == Path::new("crates/ironflowx-core/src/who.rs") {
            let code = rust::code(rule, &source);
            if code.is_empty() && lines.len() > 1 {
                writeln!(
                    output,
                    "{}: {} uses in its docs, beyond its one",
                    path.display(),
                    lines.len()
                )?;
                failed = true;
            }
            lines = code;
        }
        let capped = rule == Rule::Clock
            && [
                "crates/ironflowx-events/tests/rules.rs",
                "crates/ironflowx-execution/tests/rules.rs",
            ]
            .iter()
            .any(|p| relative == Path::new(p));
        if capped {
            if lines.len() > 1 {
                writeln!(
                    output,
                    "{}: {} uses, beyond its one helper",
                    path.display(),
                    lines.len()
                )?;
                failed = true;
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
            writeln!(output, "{}:{line}: {text}", path.display())?;
            failed = true;
        }
    }
    Ok(failed)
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
