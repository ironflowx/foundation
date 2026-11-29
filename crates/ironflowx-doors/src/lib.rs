//! The doors an Ironflow X engine is called through. A door holds no rule: it decodes a request,
//! calls `Operations` once and sends the answer back (SRV-1).

#![forbid(unsafe_code)]

#[cfg(feature = "http")]
mod http;

#[cfg(feature = "http")]
pub use http::router;

use std::future::Future;
use std::sync::{Arc, Mutex};

use ironflowx_proto::Operations;

/// What a host that cannot serve calls yet waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingOn {
    /// The engine, to open.
    Open,
    /// The control plane, to answer.
    ControlPlane,
    /// The ledger, which has failed.
    Ledger,
}

/// Whether an open engine can serve calls, asked afresh by each `/ready`.
pub trait Readiness: Send + Sync {
    fn ready(&self) -> impl Future<Output = Result<(), WaitingOn>> + Send;
}

/// Where a host puts the engine once it is open. The door admits calls only while open.
pub struct Slot<O: Operations, R: Readiness>(Mutex<State<O, R>>);

// Only the HTTP door reads what an open slot holds.
#[cfg_attr(not(feature = "http"), allow(dead_code))]
enum State<O, R> {
    Starting,
    Open(Arc<O>, Arc<R>),
    Draining,
    Closed,
}

impl<O: Operations, R: Readiness> Slot<O, R> {
    /// A slot whose engine is not open yet.
    pub const fn starting() -> Self {
        Self(Mutex::new(State::Starting))
    }

    /// Serves calls through `operations` from now on.
    ///
    /// # Panics
    ///
    /// If the slot has left Starting.
    pub fn open(&self, operations: Arc<O>, readiness: R) {
        let mut state = self.0.lock().expect("slot lock");
        assert!(matches!(*state, State::Starting), "a slot opens once");
        *state = State::Open(operations, Arc::new(readiness));
    }

    /// Refuses further admissions. Already admitted calls keep their references.
    pub fn drain(&self) {
        *self.0.lock().expect("slot lock") = State::Draining;
    }

    /// Marks the slot closed, before the host closes the engine.
    pub fn close(&self) {
        *self.0.lock().expect("slot lock") = State::Closed;
    }
}

// The guard that the door tests run. It lives in the library, not in `tests/`, so a package
// `exclude` or `include` list and `autotests = false` cannot drop it. It stops accidents, not
// evasion: `test = false` or `harness = false` on `[lib]`, a `[[test]]` written as an inline array
// of tables, or `cargo test --test http` run alone skip it. The manifest has none.
#[cfg(test)]
mod tests {
    /// The manifest this build read: the workspace's, or Cargo's normalized one in a `.crate`.
    const MANIFEST: &str = include_str!("../Cargo.toml");

    /// The test targets that need the door, each of which every build of the tests must run.
    const DOOR_TESTS: [&str; 2] = ["client", "http"];

    /// The features the guard requires on, so the only ones a door test may require.
    const ENABLED: [&str; 1] = ["http"];

    #[test]
    #[expect(
        clippy::assertions_on_constants,
        reason = "a test failure names the skipped targets; a const block would fail the build"
    )]
    fn the_door_tests_run() {
        assert!(
            cfg!(feature = "http"),
            "the feature `http` is off, so Cargo skipped the `http` and `client` tests: \
             run with `--features http`"
        );
        if let Err(why) = check(MANIFEST, &ENABLED) {
            panic!("{why}");
        }
    }

    /// Whether Cargo runs every door test, given the manifest and the features on in this build.
    fn check(manifest: &str, enabled: &[&str]) -> Result<(), String> {
        let targets = test_targets(manifest);
        for want in DOOR_TESTS {
            if !targets.iter().any(|t| t.name.as_deref() == Some(want)) {
                return Err(format!(
                    "Cargo.toml has no `[[test]]` named `{want}`, so Cargo cannot run it: \
                     does the package exclude tests/{want}.rs?"
                ));
            }
        }
        for target in &targets {
            let name = target.name.as_deref().unwrap_or("?");
            if !target.test {
                return Err(format!(
                    "the test `{name}` has `test = false`, so Cargo skips it"
                ));
            }
            if let Some(f) = target
                .required
                .iter()
                .find(|f| !enabled.contains(&f.as_str()))
            {
                return Err(format!(
                    "the test `{name}` requires the feature `{f}`, off here, so Cargo skips it"
                ));
            }
        }
        Ok(())
    }

    struct Target {
        name: Option<String>,
        test: bool,
        required: Vec<String>,
    }

    /// The manifest's `[[test]]` tables.
    fn test_targets(manifest: &str) -> Vec<Target> {
        let mut targets = Vec::new();
        let mut in_test = false;
        for statement in statements(manifest) {
            if statement.starts_with('[') {
                let header: String = statement.chars().filter(|c| !c.is_whitespace()).collect();
                in_test = header == "[[test]]";
                if in_test {
                    targets.push(Target {
                        name: None,
                        test: true,
                        required: Vec::new(),
                    });
                }
                continue;
            }
            let (Some(target), Some((key, value))) = (
                targets.last_mut().filter(|_| in_test),
                statement.split_once('='),
            ) else {
                continue;
            };
            match key
                .trim()
                .trim_matches(['"', '\''])
                .replace('_', "-")
                .as_str()
            {
                "name" => target.name = strings(value).into_iter().next(),
                "test" => target.test = value.trim() != "false",
                "required-features" => target.required = strings(value),
                _ => {}
            }
        }
        targets
    }

    /// The manifest's headers and `key = value` lines, a multi-line array joined, comments cut.
    fn statements(manifest: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut current = String::new();
        let (mut quote, mut escaped, mut comment, mut depth) = (None, false, false, 0_usize);
        for c in manifest.chars() {
            if let Some(q) = quote {
                current.push(c);
                if escaped {
                    escaped = false;
                } else if q == '"' && c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            if comment && c != '\n' {
                continue;
            }
            comment = false;
            match c {
                '#' => comment = true,
                '\n' if depth == 0 => out.push(std::mem::take(&mut current)),
                _ => {
                    match c {
                        '"' | '\'' => quote = Some(c),
                        '[' | '{' => depth += 1,
                        ']' | '}' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    current.push(c);
                }
            }
        }
        out.push(current);
        out.into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// The quoted strings in a value, in order.
    fn strings(value: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = value.chars();
        while let Some(q) = chars.next() {
            if q != '"' && q != '\'' {
                continue;
            }
            let mut s = String::new();
            while let Some(c) = chars.next() {
                match c {
                    _ if c == q => break,
                    '\\' if q == '"' => s.extend(chars.next()),
                    _ => s.push(c),
                }
            }
            out.push(s);
        }
        out
    }

    /// A manifest like Cargo's normalized one, with the door tests in both array styles.
    const VALID: &str = r#"
[package]
name = "http" # a package name, not a test
autotests = false

[lib]
name = "client"
path = "src/lib.rs"

[features]
http = [
    "dep:axum", # a comment in an array: ] [[test]]
]

[[bin]]
name = "tool"
test = false

[[test]]
name = "client"
path = "tests/client.rs"
required-features = ["http"]

# [[test]]
# name = "skipped"
# test = false

[[test]]
name = 'http'
"required-features" = [
    "http", # the one feature
]
"#;

    fn with(from: &str, to: &str) -> String {
        assert!(VALID.contains(from), "the fixture has no {from:?}");
        VALID.replacen(from, to, 1)
    }

    #[test]
    fn the_manifest_check_passes_both_door_tests() {
        assert_eq!(check(VALID, &ENABLED), Ok(()));
    }

    #[test]
    fn the_manifest_check_fails_without_the_client_test() {
        let manifest = with(
            "[[test]]\nname = \"client\"",
            "[[example]]\nname = \"client\"",
        );
        assert_eq!(
            check(&manifest, &ENABLED),
            Err(
                "Cargo.toml has no `[[test]]` named `client`, so Cargo cannot run it: \
                 does the package exclude tests/client.rs?"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_manifest_check_fails_without_the_http_test() {
        let manifest = with("name = 'http'", "name = 'other'");
        assert_eq!(
            check(&manifest, &ENABLED),
            Err(
                "Cargo.toml has no `[[test]]` named `http`, so Cargo cannot run it: \
                 does the package exclude tests/http.rs?"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_manifest_check_fails_on_test_false() {
        let manifest = with("path = \"tests/client.rs\"", "test = false");
        assert_eq!(
            check(&manifest, &ENABLED),
            Err("the test `client` has `test = false`, so Cargo skips it".to_owned())
        );
    }

    #[test]
    fn the_manifest_check_fails_on_a_second_required_feature() {
        let manifest = with("\"http\", # the one feature", "\"http\",\n    \"tls\",");
        assert_eq!(
            check(&manifest, &ENABLED),
            Err(
                "the test `http` requires the feature `tls`, off here, so Cargo skips it"
                    .to_owned()
            )
        );
    }
}
