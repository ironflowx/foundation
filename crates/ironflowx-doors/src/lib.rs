//! The doors an Ironflow X engine is called through. A door holds no rule: it decodes a request,
//! calls `Operations` once and sends the answer back (SRV-1).
//!
//! Enable the `http` feature for the HTTP door.

#![cfg_attr(
    feature = "http",
    doc = r#"
[`router`] serves the RPCs and both probes at their usual paths.
A host that owns its root `/health` can merge [`rpc_routes`] into its app and mount
[`probe_routes`] separately. The host's fallback handles paths absent from the app,
including unknown RPCs. Axum returns 404 by default.
The combined router logs unknown RPCs it answers with the default 404.

```
use std::sync::Arc;

use axum::{Router, http::StatusCode, routing::get};
use ironflowx_doors::{Readiness, Slot, probe_routes, rpc_routes};
use ironflowx_proto::Operations;

fn app<O: Operations + 'static, R: Readiness + 'static>(slot: Arc<Slot<O, R>>) -> Router {
    Router::new()
        .route("/health", get(|| async { "host is up" }))
        .fallback(|| async { (StatusCode::NOT_FOUND, "no such route") })
        .merge(rpc_routes(slot.clone()))
        .nest("/engine", probe_routes(slot))
}
```

This app serves the door's probes at `/engine/health` and `/engine/ready`. To mount
the whole door under `/engine`, use `Router::new().nest("/engine", router(slot))`.
Point `ironflowx_proto::Client::new` at the RPC base URL, for example
`http://localhost:8080/engine` when the RPCs are nested there.
"#
)]
#![forbid(unsafe_code)]

#[cfg(feature = "http")]
mod http;

#[cfg(feature = "http")]
pub use http::{probe_routes, router, rpc_routes};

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
// evasion. Still past it: `test = false` on `[lib]`, or `cargo test --test http` run alone, which
// skip the guard; a key escape such as `"te\u0073t" = false`, which the reader does not decode; a
// `'''` or `"""` string holding an odd count of its quote, which hides the keys after it; a
// file-level `#![cfg(...)]` that empties a test; and an omitted `path`, which pins no file: Cargo
// may build `tests/<name>/main.rs` instead of `tests/<name>.rs`. It refuses some manifests Cargo
// runs in full: door tests left to auto-discovery or written as an inline `test = [{ … }]`, a
// quoted header such as `[["test"]]`, a `\u` escape in a name, path or feature such as
// `"h\u0074tp"`, a triple-quoted feature such as `"""http"""`, an equivalent path such as
// `path = "./tests/client.rs"`, and an odd-quote `'''` or `"""` string before the door tables.
#[cfg(test)]
mod tests {
    /// The manifest this build read: the workspace's, or Cargo's normalized one in a `.crate`.
    const MANIFEST: &str = include_str!("../Cargo.toml");

    /// The test targets that need the door, each of which every build of the tests must run.
    const DOOR_TESTS: [&str; 2] = ["client", "http"];

    /// The one feature the guard requires on, so the only one a door test may require.
    const ENABLED: &str = "http";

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
        if let Err(why) = check(MANIFEST) {
            panic!("{why}");
        }
    }

    /// Whether Cargo runs every door test, from its file, given only `http` on.
    fn check(manifest: &str) -> Result<(), String> {
        let targets = test_targets(manifest);
        for name in DOOR_TESTS {
            let found: Vec<_> = targets
                .iter()
                .filter(|t| t.name.as_deref() == Some(name))
                .collect();
            if found.is_empty() {
                return Err(format!(
                    "Cargo.toml has no `[[test]]` named `{name}`, so Cargo cannot run it: \
                     does the package exclude tests/{name}.rs?"
                ));
            }
            let default = format!("tests/{name}.rs");
            for target in found {
                if !target.test {
                    return Err(format!(
                        "door test `{name}` has `test = false`, so Cargo skips it"
                    ));
                }
                if let Some(path) = target.path.as_deref().filter(|p| *p != default) {
                    return Err(format!(
                        "door test `{name}` sets path = `{path}`; expected `{default}`"
                    ));
                }
                if let Some(f) = target.required.iter().find(|f| *f != ENABLED) {
                    return Err(format!(
                        "door test `{name}` requires feature `{f}`; \
                         the door tests must run with `{ENABLED}` alone"
                    ));
                }
            }
        }
        Ok(())
    }

    struct Target {
        name: Option<String>,
        path: Option<String>,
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
                        path: None,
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
            match key.trim().trim_matches(['"', '\'']) {
                "name" => target.name = strings(value).into_iter().next(),
                "path" => target.path = strings(value).into_iter().next(),
                "test" => target.test = value.trim() != "false",
                "required-features" => target.required = strings(value),
                _ => {}
            }
        }
        targets
    }

    /// The manifest's headers and `key = value` lines, a multi-line array or inline table joined,
    /// comments cut.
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
        out.into_iter().map(|s| s.trim().to_owned()).collect()
    }

    /// The quoted strings in a value, in order. An escape is kept as written: no name, path or
    /// feature the guard accepts has one.
    fn strings(value: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = value.chars();
        while let Some(q) = chars.next() {
            if q == '"' || q == '\'' {
                out.push(chars.by_ref().take_while(|&c| c != q).collect());
            }
        }
        out
    }

    /// A manifest like Cargo's normalized one, sent with CRLF and no final newline. Each line a
    /// reader rule handles is one that rule's loss would misread: comments and strings holding
    /// `[`, `#` and `=`, a `\` that ends a literal string, an indented header with spaces, quoted
    /// keys and values, a non-door `[[test]]`, and a `[[bin]]` after the last `[[test]]`.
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

[[test]]
# a [ in a comment
description = "a \"[door\" # ] ="
dir = 'C:\[door # ]\'
name = "client"
path = "tests/client.rs"
required-features = ["http"]

[[test]]
name = "other" # not a door test, so the guard ignores it
path = "tests/other.rs"
test = false
required-features = ["tls"]

# [[test]]
# name = "skipped"
# test = false

  [[ test ]]
  name = 'http'
  "required-features" = [
      'http', # the one feature
  ]

[[bin]]
name = "tool"
required-features = ["tls"]
test = false
"#;

    fn crlf(manifest: &str) -> String {
        manifest.trim_end().replace('\n', "\r\n")
    }

    fn with(from: &str, to: &str) -> String {
        assert!(VALID.contains(from), "the fixture has no {from:?}");
        crlf(&VALID.replacen(from, to, 1))
    }

    #[test]
    fn the_manifest_check_passes_both_door_tests() {
        assert_eq!(check(&crlf(VALID)), Ok(()));
    }

    #[test]
    fn the_manifest_check_passes_an_explicit_default_path() {
        let manifest = with(
            "  name = 'http'",
            "  name = 'http'\n  path = 'tests/http.rs'",
        );
        assert_eq!(check(&manifest), Ok(()));
    }

    #[test]
    fn the_manifest_check_fails_without_the_client_test() {
        let manifest = with("[[test]]\n# a [", "[[example]]\n# a [");
        assert_eq!(
            check(&manifest),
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
            check(&manifest),
            Err(
                "Cargo.toml has no `[[test]]` named `http`, so Cargo cannot run it: \
                 does the package exclude tests/http.rs?"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_manifest_check_fails_on_test_false() {
        let manifest = with(
            "path = \"tests/client.rs\"",
            "path = \"tests/client.rs\"\ntest = false",
        );
        assert_eq!(
            check(&manifest),
            Err("door test `client` has `test = false`, so Cargo skips it".to_owned())
        );
    }

    #[test]
    fn the_manifest_check_fails_on_a_redirected_path() {
        let manifest = with("tests/client.rs", "tests/other.rs");
        assert_eq!(
            check(&manifest),
            Err(
                "door test `client` sets path = `tests/other.rs`; expected `tests/client.rs`"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_manifest_check_fails_on_a_second_required_feature() {
        let manifest = with("'http', # the one feature", "'http',\n      \"tls\",");
        assert_eq!(
            check(&manifest),
            Err(
                "door test `http` requires feature `tls`; the door tests must run with `http` alone"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_manifest_check_reads_every_door_test_to_the_last_line() {
        let manifest = with("[[bin]]\nname = \"tool\"", "[[test]]\nname = \"http\"");
        assert_eq!(
            check(&manifest),
            Err("door test `http` has `test = false`, so Cargo skips it".to_owned())
        );
    }

    #[test]
    fn the_manifest_check_skips_a_test_key_in_a_multi_line_inline_table() {
        let manifest = with(
            "path = \"tests/client.rs\"",
            "path = \"tests/client.rs\"\ntest = false\nmetadata = {\n  test = true\n}",
        );
        assert_eq!(
            check(&manifest),
            Err("door test `client` has `test = false`, so Cargo skips it".to_owned())
        );
    }

    #[test]
    fn the_manifest_check_passes_test_false_in_a_multi_line_inline_table() {
        let manifest = with(
            "path = \"tests/client.rs\"",
            "path = \"tests/client.rs\"\nmetadata = {\n  test = false\n}",
        );
        assert_eq!(check(&manifest), Ok(()));
    }
}
