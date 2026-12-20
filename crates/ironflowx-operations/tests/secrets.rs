//! TEN-3, end to end: no secret an engine makes, is given or is shown is stored in its data
//! directory, while it runs or once it is closed, or printed by its process. The key hook
//! (`__fault-points`) tells even of a key the engine makes and returns to no one. No published
//! crate depends on a logging one (`cargo tree`, run for #101), so what a process prints is all it
//! logs: this test runs itself as a child that plays a host, which prints every answer and error it
//! gets.

mod leak;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use ironflowx_authz::{mint, parse};
use ironflowx_cell::{ManualClock, new_env_ref};
use ironflowx_core::{Clock, EnvRef, ErrorKind, KeyId, Scope, Secret, Timestamp, set_key_hook};
use ironflowx_operations::{Engine, EngineError, Opened, recover_admin_key};
use ironflowx_proto::{
    Call, CreateKeyRequest, EmitBatchRequest, EmitRequest, GetEventRequest,
    ListEnvironmentsRequest, ListEventsRequest, ListKeysRequest, OpError, Operations,
    RevokeKeyRequest, WhoamiRequest,
};
use ironflowx_store::{Bootstrap, BootstrapState, ControlPlane, RecoverError};
use leak::{COPY_BOUND, files, files_timed, files_within, latin1, leak, leak_in};

const T: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;
/// Where the child writes its secrets for its parent.
const TOLD: &str = "IRONFLOWX_TEST_TOLD_SECRETS";
/// The directory of the child of `a_copy_ends_or_fails_in_time`, whose `bin` is first on its
/// `PATH`.
const STAND_IN: &str = "IRONFLOWX_TEST_STAND_IN";

const fn at(ms: i64) -> Timestamp {
    Timestamp::from_millis(ms)
}

/// The environment and the text of every key the engine made that it told the hook of.
static MINTED: Mutex<Vec<(EnvRef, String)>> = Mutex::new(Vec::new());

fn minted(env: EnvRef, id: KeyId, secret: Option<&Secret>) {
    if let Some(secret) = secret {
        let text = secret.expose().to_owned();
        assert_eq!(text[4..40], id.to_string(), "told of another key");
        println!("{}", announced(&text));
        MINTED.lock().unwrap().push((env, text));
    }
}

/// A key as the child announces it to its parent: its ID and a hash of its text.
fn announced(key: &str) -> String {
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    format!("a key: {} {:016x}", &key[4..40], hash.finish())
}

/// What a host does, and every secret in it.
struct Host {
    root: tempfile::TempDir,
    clock: ManualClock,
    /// Every key's text, and which are stored.
    secrets: Vec<(String, bool)>,
}

impl Host {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            clock: ManualClock::new(at(T)),
            secrets: Vec::new(),
        }
    }

    /// Keeps a secret to search for; its text.
    fn keep(&mut self, key: &Secret, stored: bool) -> String {
        let text = key.expose().to_owned();
        println!("{}", announced(&text));
        self.secrets.push((text.clone(), stored));
        text
    }

    /// Opens the engine, with `seed` if given, keeping what it returns.
    async fn open(&mut self, seed: Option<&str>) -> Result<(Engine, Option<String>), EngineError> {
        let seed = seed.map(|s| Secret::new(s.to_owned()));
        let opened = Engine::open(self.root.path(), self.clock.clone(), seed.as_ref()).await;
        let Opened {
            engine,
            minted,
            lost_secret,
            seed,
        } = opened.inspect_err(|e| println!("open: {e} {e:?}"))?;
        println!("opened: lost {lost_secret}, seed {seed:?}");
        Ok((engine, minted.map(|key| self.keep(&key, true))))
    }

    /// Every secret so far: the host's, and those the engine made.
    fn all(&self) -> BTreeSet<String> {
        let minted = MINTED.lock().unwrap().clone();
        let kept = self.secrets.iter().map(|(key, _)| key.clone());
        kept.chain(minted.into_iter().map(|(_, key)| key)).collect()
    }

    /// A refused recovery, which makes a key of the root's environment all the same.
    fn refused_recovery(&self) -> RecoverError {
        let told = || MINTED.lock().unwrap().len();
        let before = told();
        let recovered = recover_admin_key(self.root.path(), self.clock.clone());
        let refused = recovered.err().expect("a refused recovery");
        println!("recover: {refused} {refused:?}");
        let (BootstrapState::Unmarked { env } | BootstrapState::Marked { env }) =
            ControlPlane::bootstrap_state(&self.root.path().join("control.db")).unwrap()
        else {
            panic!("no bootstrap");
        };
        assert_eq!(told(), before + 1, "a recovered key is told");
        assert_eq!(MINTED.lock().unwrap().last().unwrap().0, env);
        refused
    }

    /// No file of the root, or any path in it, holds a secret. The search does read what is
    /// stored: the key stored last is found by its ID in the WAL while the engine runs, and every
    /// stored key's is in `control.db` once it is closed, with no WAL left.
    fn search(&self, running: bool, case: &str) {
        let files = files(self.root.path());
        let secrets = self.all();
        for file in &files {
            let held = leak_in(file, secrets.iter().map(String::as_str));
            assert_eq!(held, None, "{case}: {:?} holds a secret", file.0);
        }
        let file = |name: &str| {
            let found = files.iter().find(|(path, _)| path == Path::new(name));
            found.map(|(_, bytes)| bytes)
        };
        let side = [file("control.db-wal"), file("control.db-shm")];
        let mut stored = self.secrets.iter().filter(|(_, stored)| *stored);
        if running {
            let [Some(wal), Some(shm)] = side else {
                panic!("{case}: {side:?}");
            };
            let (last, _) = stored.next_back().expect("a stored key");
            assert!(wal.contains(&last[4..40]), "{case}: the WAL is not read");
            assert!(!shm.is_empty(), "{case}: the shared memory is not read");
        } else {
            assert_eq!(side, [None, None], "{case}");
            let control = file("control.db").expect("control.db");
            assert!(
                stored.all(|(key, _)| control.contains(&key[4..40])),
                "{case}"
            );
        }
        println!("searched: {case}");
    }
}

/// Every operation with `key`, a key of all four scopes if it `works`, every answer printed and
/// as expected.
async fn every_call(engine: &Engine, key: &str, works: bool) {
    let cx = || Call::with_key(Secret::new(key.to_owned()));
    println!("{:?}", cx());
    let emit = || EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    let emitted = engine.emit(&cx(), emit()).await;
    let event_id = emitted.as_ref().map(|e| e.event_id.to_string());
    let event_id = event_id.unwrap_or_default();
    let items = vec![emit()];
    let batch = engine.emit_batch(&cx(), EmitBatchRequest { items }).await;
    let got = engine
        .get_event(&cx(), GetEventRequest::EventId(event_id))
        .await;
    let req = ListEventsRequest {
        limit: None,
        cursor: None,
        name: None,
    };
    let events = engine.list_events(&cx(), req).await;
    let me = engine.whoami(&cx(), WhoamiRequest {}).await;
    let req = ListEnvironmentsRequest {};
    let envs = engine.list_environments(&cx(), req).await;
    let keys = engine.list_keys(&cx(), ListKeysRequest::default()).await;
    let key_id = "none".into();
    let revoked = engine.revoke_key(&cx(), RevokeKeyRequest { key_id }).await;
    // Refused, whoever asks, its key made all the same if the caller is admitted.
    let req = CreateKeyRequest {
        label: Some("\n".into()),
        ..CreateKeyRequest::default()
    };
    let created = engine.create_key(&cx(), req).await;
    println!("{emitted:?} {batch:?} {got:?} {events:?} {me:?} {envs:?} {keys:?}");
    println!("{revoked:?} {created:?}");

    // `None` for a success.
    type Answer = Option<OpError>;
    let error = |kind, message: &str, hint: Option<&str>| {
        let (message, hint) = (message.to_owned(), hint.map(str::to_owned));
        Some(OpError {
            reason: None,
            kind,
            message,
            hint,
        })
    };
    let answers: [Answer; 9] = [
        emitted.err(),
        batch.err(),
        got.err(),
        events.err(),
        me.err(),
        envs.err(),
        keys.err(),
        revoked.err(),
        created.err(),
    ];
    let mut expected: [Answer; 9] = Default::default();
    if works {
        let label = "a label is at most 128 bytes, with no control character";
        expected[7] = error(ErrorKind::NotFound, "key not found", None);
        expected[8] = error(ErrorKind::Invalid, label, None);
    } else {
        // Only a malformed key's refusal hints.
        let malformed = parse(&Secret::new(key.to_owned())).is_err();
        let hint = "a key is ixk_<key-id>_<secret>: 84 characters, a lowercase UUIDv7 key ID and \
                    43 base64url characters";
        let hint = malformed.then_some(hint);
        expected.fill(error(ErrorKind::Unauthenticated, "invalid API key", hint));
    }
    assert_eq!(answers, expected);
}

/// A key of all four scopes that `by` creates, expiring at `expires_at`.
async fn create(host: &mut Host, engine: &Engine, by: &str, expires_at: Option<i64>) -> String {
    let req = CreateKeyRequest {
        scopes: BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin, Scope::Execute]),
        expires_at: expires_at.map(at),
        label: Some("agent-7".into()),
        if_label_absent: false,
    };
    let cx = Call::with_key(Secret::new(by.to_owned()));
    let created = engine.create_key(&cx, req).await.unwrap();
    println!("{created:?}");
    host.keep(&created.key, true)
}

/// A key's text, its ID from `n` and its secret 32 distinct bytes from `n` on.
fn key(n: u8) -> Secret {
    let id = format!("019a9f3e-7c2b-7d41-8a3e-2000000000{n:02x}");
    let secret = std::array::from_fn(|i| n.wrapping_add(u8::try_from(i).unwrap()));
    mint(id.parse().unwrap(), secret).0
}

/// One root: bootstrapped, each operation called with valid and malformed keys, keys created,
/// expired, revoked and recovered, then seeds applied and refused.
async fn bootstrapped_root() -> Host {
    let mut host = Host::new();
    let (engine, minted) = host.open(None).await.unwrap();
    let admin = minted.expect("the bootstrap key");
    host.search(true, "bootstrapped");
    every_call(&engine, &admin, true).await;

    let created = create(&mut host, &engine, &admin, None).await;
    let expiring = create(&mut host, &engine, &created, Some(T + HOUR)).await;
    host.search(true, "created");
    every_call(&engine, &created, true).await;
    host.clock.set(at(T + HOUR));
    every_call(&engine, &expiring, false).await;

    // Malformed keys that hold a secret, then a well-formed key no one has, and a wrong secret.
    for text in [
        format!("Bearer {admin}"),
        format!("{admin} "),
        admin[..83].to_owned(),
        admin[4..].to_owned(),
    ] {
        every_call(&engine, &text, false).await;
    }
    let unknown = host.keep(&key(1), false);
    every_call(&engine, &unknown, false).await;
    let wrong = format!("{}{}", &admin[..41], &unknown[41..]);
    every_call(&engine, &wrong, false).await;
    host.search(true, "called");

    let control = rusqlite::Connection::open(host.root.path().join("control.db")).unwrap();
    control
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON keys BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let refused = host.refused_recovery();
    assert!(matches!(refused, RecoverError::Store(_)));
    assert_eq!(refused.to_string(), "control plane: injected");
    control.execute_batch("DROP TRIGGER fail;").unwrap();
    drop(control);
    let recovered = recover_admin_key(host.root.path(), host.clock.clone()).unwrap();
    let recovered = host.keep(&recovered, true);
    every_call(&engine, &recovered, true).await;
    let cx = Call::with_key(Secret::new(recovered));
    let key_id = admin[4..40].to_owned();
    let revoked = engine.revoke_key(&cx, RevokeKeyRequest { key_id }).await;
    revoked.expect("revoked");
    every_call(&engine, &admin, false).await;
    host.search(true, "recovered and revoked");
    engine.close().await;
    host.search(false, "closed");

    let a = host.keep(&key(2), true);
    let malformed = &a[..83];
    let refused = host.open(Some(malformed)).await.err();
    assert!(matches!(refused, Some(EngineError::MalformedSeed)));
    let (engine, _) = host.open(Some(&a)).await.unwrap();
    every_call(&engine, &a, true).await;
    host.search(true, "seeded");
    engine.close().await;
    host.search(false, "closed after a seed");

    let conflicting = host.keep(&key(4), false);
    let conflicting = format!("{}{}", &a[..41], &conflicting[41..]);
    let refused = host.open(Some(&conflicting)).await.err();
    assert!(matches!(refused, Some(EngineError::SeedConflict)));
    let b = host.keep(&key(3), true);
    let (engine, _) = host.open(Some(&b)).await.unwrap();
    every_call(&engine, &a, false).await;
    host.search(true, "rotated");
    engine.close().await;
    host.search(false, "closed after a rotation");
    host
}

/// A root bootstrapped by a seed.
async fn seeded_root() -> Host {
    let mut host = Host::new();
    let seed = host.keep(&key(5), true);
    let (engine, _) = host.open(Some(&seed)).await.unwrap();
    every_call(&engine, &seed, true).await;
    host.search(true, "bootstrapped by a seed");
    engine.close().await;
    host.search(false, "closed, bootstrapped by a seed");
    host
}

/// A root whose first open died before its mark: the next one replaces the minted key.
async fn finished_root() -> Host {
    let mut host = Host::new();
    let lost = key(6);
    let bootstrap = Bootstrap {
        env: new_env_ref(),
        tenant: "019a9f3e-7c2b-7d41-8a3e-100000000001".parse().unwrap(),
        project: "019a9f3e-7c2b-7d41-8a3e-100000000002".parse().unwrap(),
        key: parse(&lost).unwrap(),
        by_seed: false,
    };
    let control = ControlPlane::open(&host.root.path().join("control.db")).unwrap();
    let clock: &dyn Clock = &host.clock;
    control.ensure_bootstrap(&bootstrap, clock).unwrap();
    drop(control);
    host.keep(&lost, true);
    assert!(matches!(host.refused_recovery(), RecoverError::NotReady));
    let (engine, replacement) = host.open(None).await.unwrap();
    every_call(&engine, &replacement.expect("a replacement"), true).await;
    host.search(true, "finished");
    engine.close().await;
    host.search(false, "closed, finished");
    host
}

/// What the child runs: every secret to `told`, once nothing more is printed.
async fn play(told: &Path) {
    set_key_hook(minted);
    let mut keys = BTreeSet::new();
    for host in [
        bootstrapped_root().await,
        seeded_root().await,
        finished_root().await,
    ] {
        keys.extend(host.all());
    }
    let lines: Vec<String> = keys.into_iter().collect();
    std::fs::write(told, lines.join("\n")).unwrap();
}

#[test]
fn no_secret_is_stored_or_logged() {
    if let Some(told) = std::env::var_os(TOLD) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        return rt.block_on(play(Path::new(&told)));
    }
    // The search finds each half alone, however written. Two probes: bytes below 16 are what tell
    // a padded list from one that is not; those above 127 make a text with `-` and `_`.
    let (low, high): (Vec<u8>, Vec<u8>) = ((0..32).collect(), (224..=255).collect());
    let (low_key, high_key) = (key(0), key(224));
    let text = "4OHi4-Tl5ufo6err7O3u7_Dx8vP09fb3-Pn6-_z9_v8";
    assert_eq!(&high_key.expose()[41..], text);
    for (probe, whole) in [
        (&low_key, low.as_slice()),
        (&high_key, &high),
        (&high_key, text.as_bytes()),
    ] {
        let (first, second) = whole.split_at(whole.len() / 2);
        for half in [first, second] {
            let spaced = |pad: fn(&u8) -> String| {
                let each: Vec<String> = half.iter().map(pad).collect();
                each.join(" ")
            };
            for form in [
                latin1(half),
                spaced(|b| format!("{b:02x}")).replace(' ', ""),
                spaced(|b| format!("{b:02X}")).replace(' ', ""),
                spaced(|b| format!("{b:02x}")),
                format!("{half:?}"),
                format!("{half:?}").replace(' ', ""),
                format!("{half:#?}"),
                format!("{half:x?}"),
                format!("{half:X?}"),
                format!("{half:02x?}"),
                format!("{half:02X?}"),
                format!("{half:#x?}"),
                format!("{half:#x?}").replace("0x", "0X"),
                half.escape_ascii().to_string(),
            ] {
                let found = leak(&form, [probe.expose()]);
                assert!(found.is_some_and(|f| f.starts_with("a secret")), "{form}");
            }
        }
    }
    for half in ["4OHi4+Tl5ufo6err7O3u7", "/Dx8vP09fb3+Pn6+/z9/v8"] {
        assert_eq!(leak(half, [high_key.expose()]), Some("a secret's text"));
    }
    // And each half within base64 of what holds it, alone after `key_<id>_`, `xkey_<id>_` and
    // `Bearer key_<id>_`; then a whole `Authorization` value's; then the first half and the bits
    // after an `x`. So at each place in a group.
    for form in [
        "a2V5XzAxOWE5ZjNlLTdjMmItN2Q0MS04YTNlLTIwMDAwMDAwMDBlMF80T0hpNC1UbDV1Zm82ZXJyN08zdTcuLi4uLi4uLi4uLi4uLi4uLi4uLi4u",
        "a2V5XzAxOWE5ZjNlLTdjMmItN2Q0MS04YTNlLTIwMDAwMDAwMDBlMF8uLi4uLi4uLi4uLi4uLi4uLi4uLi5fRHg4dlAwOWZiMy1QbjYtX3o5X3Y4",
        "eGtleV8wMTlhOWYzZS03YzJiLTdkNDEtOGEzZS0yMDAwMDAwMDAwZTBfNE9IaTQtVGw1dWZvNmVycjdPM3U3Li4uLi4uLi4uLi4uLi4uLi4uLi4uLg==",
        "eGtleV8wMTlhOWYzZS03YzJiLTdkNDEtOGEzZS0yMDAwMDAwMDAwZTBfLi4uLi4uLi4uLi4uLi4uLi4uLi4uX0R4OHZQMDlmYjMtUG42LV96OV92OA==",
        "QmVhcmVyIGtleV8wMTlhOWYzZS03YzJiLTdkNDEtOGEzZS0yMDAwMDAwMDAwZTBfNE9IaTQtVGw1dWZvNmVycjdPM3U3Li4uLi4uLi4uLi4uLi4uLi4uLi4uLg==",
        "QmVhcmVyIGtleV8wMTlhOWYzZS03YzJiLTdkNDEtOGEzZS0yMDAwMDAwMDAwZTBfLi4uLi4uLi4uLi4uLi4uLi4uLi4uX0R4OHZQMDlmYjMtUG42LV96OV92OA==",
        "QmVhcmVyIGl4a18wMTlhOWYzZS03YzJiLTdkNDEtOGEzZS0yMDAwMDAwMDAwZTBfNE9IaTQtVGw1dWZvNmVycjdPM3U3X0R4OHZQMDlmYjMtUG42LV96OV92OA==",
        "eDRPSGk0LVRsNXVmbzZlcnI3TzN1Ny4uLi4uLi4uLi4uLi4uLi4uLi4uLi4=",
        "eODh4uPk5ebn6Onq6+zt7u/w8fLz9PX29/j5+vv8/f7/",
    ] {
        for form in [form.to_owned(), form.replace('+', "-").replace('/', "_")] {
            let found = leak(&form, [high_key.expose()]);
            assert_eq!(found, Some("a secret in base64"), "{form}");
        }
    }
    // Not the high bytes of another.
    let others: Vec<u8> = high.iter().rev().copied().collect();
    assert_eq!(leak(&latin1(&others), [high_key.expose()]), None);
    // And a whole key it does not know; not the format a hint names.
    let unknown = format!("x {}", key(8).expose());
    assert_eq!(leak(&unknown, [high_key.expose()]), Some("a key's text"));
    assert_eq!(leak("ixk_<key-id>_<secret>", [high_key.expose()]), None);
    // It reads a file, and the path of one and of a directory, also one that is raw bits, or bits
    // written as the characters of those numbers; and the target of a link, as it reads a path.
    let accents = "\u{e9}".repeat(16);
    let id = "019a9f3e-7c2b-7d41-8a3e-2000000000ff".parse().unwrap();
    let accented = mint(id, accents.as_bytes().try_into().unwrap()).0;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(text)).unwrap();
    std::fs::create_dir(dir.path().join(&accents[..16])).unwrap();
    std::fs::create_dir(dir.path().join(latin1(&high[..16]))).unwrap();
    std::fs::write(dir.path().join(&text[..21]), "").unwrap();
    std::fs::write(dir.path().join("file"), text).unwrap();
    std::fs::write(dir.path().join("fine"), "fine").unwrap();
    let high_chars = latin1(&high[..16]);
    for (link, to) in [
        ("text_link", text),
        ("bits_link", &accents[..16]),
        ("chars_link", &high_chars),
        ("fine_link", "fine"),
    ] {
        std::os::unix::fs::symlink(to, dir.path().join(link)).unwrap();
    }
    let held = files(dir.path());
    let keys = || [high_key.expose(), accented.expose()];
    let held = held
        .iter()
        .map(|f| (f.0.as_path(), leak_in(f, keys()).is_some()));
    let mut held: Vec<_> = held.collect();
    held.sort();
    let expected = [
        (&text[..21], true),
        (text, true),
        ("bits_link", true),
        ("chars_link", true),
        ("file", true),
        ("fine", false),
        ("fine_link", false),
        ("text_link", true),
        (&high_chars, true),
        (&accents[..16], true),
    ];
    assert_eq!(held, expected.map(|(path, held)| (Path::new(path), held)));

    let dir = tempfile::tempdir().unwrap();
    let told = dir.path().join("told");
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "no_secret_is_stored_or_logged", "--nocapture"])
        .env(TOLD, &told)
        .env("RUST_BACKTRACE", "full")
        .env("RUST_LOG", "trace")
        .output()
        .unwrap();
    let logs = format!("{}{}", latin1(&child.stdout), latin1(&child.stderr));
    assert!(child.status.success(), "{logs}");
    // The logs are the host's: what it printed of each root, and of each refusal.
    for printed in [
        "searched: closed after a rotation",
        "searched: closed, bootstrapped by a seed",
        "searched: closed, finished",
        "invalid API key",
        r#"recover: control plane: injected Store(Failed("injected"))"#,
        "recover: the bootstrap is not finished NotReady",
        "malformed seed",
        "the seed's key ID is already another key",
    ] {
        assert!(logs.contains(printed), "{printed}");
    }
    let told = std::fs::read_to_string(told).unwrap();
    let keys: BTreeSet<&str> = told.lines().collect();
    // Kept: of the bootstrapped root, the seeded one, and the finished one; and one for each
    // refused `create_key` of a key that works, and for each refused recovery. Each is the one the
    // child announced.
    assert_eq!(keys.len(), 8 + 1 + 2 + 6 + 2);
    for key in &keys {
        assert!(logs.contains(&announced(key)), "{}", &key[4..40]);
    }
    assert_eq!(leak(&logs, keys), None, "the logs hold a secret");
}

/// `files` ends, or fails, in time. A FIFO in the directory is listed with no bytes: `cp -R` copies
/// it as a FIFO, with macOS's `cp` and GNU's alike, and a read of it waits for a writer. A file in
/// a directory under the root is listed. A link is listed with its target, whether it leads to a
/// file in the root, to a file, a directory or a FIFO out of it, or to nothing: never with the
/// bytes of a file it leads to, nor with what is under a directory it leads to. A read through the
/// link to the FIFO waits for a writer. So a `files` that reads through links fails this test at
/// its wait, also one that does not use what it reads. A root that is a link is listed from the
/// copy, not read through the link. A relative root that starts with `-` is listed: `cp` gets it as
/// a path, not as an option. And a copy fails with a message: one that fails names the root and
/// the exit status, and one that does not end within its bound names the root and the bound, asks
/// to sleep 10 ms between two looks at `cp`, ends at the first look at or after the bound, on a
/// clock and a sleep that the test scripts, and not before the bound on the real clock, and leaves
/// no `cp`. A copy whose look finds no child with the ID of `cp`, as when another waiter reaped
/// `cp` before the look, fails with the error of that look, and then sends no signal to that ID.
/// `cp` gets the stdin, stdout and stderr of its caller, and no other file of its caller, not even
/// one whose close-on-exec is clear. No file makes `cp -R` wait, and
/// only `cp` can change the original between the copy and the read, so a child of this test finds
/// a `cp` of its own first on its `PATH`. The child's stdin has no end while this test runs, so a
/// stand-in `cp` that reads it to its end runs until it is killed. Each wait of this test is longer
/// than the times that the waits in it allow together. The child, and each process that it starts,
/// are in a [`Group`] that this test kills before it checks what the child did, also when `files`
/// does not kill `cp`.
#[test]
fn a_copy_ends_or_fails_in_time() {
    if let Some(dir) = std::env::var_os(STAND_IN) {
        return past_the_bound(Path::new(&dir));
    }
    // Each `mkfifo` is in a `Group` from its start, so it ends with this test.
    let mkfifo = |at: &Path| {
        let mut group = Group::new();
        let made = ended(
            group.start(Command::new("mkfifo").arg(at)),
            Duration::from_secs(60),
        );
        drop(group);
        assert!(made.expect("mkfifo did not end within 60 s").success());
    };
    let dir = tempfile::tempdir().unwrap();
    mkfifo(&dir.path().join("fifo"));
    std::fs::write(dir.path().join("file"), "bytes").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub").join("inner"), "inner").unwrap();
    // Relative, so the link in the copy is to the file in the copy.
    std::os::unix::fs::symlink("file", dir.path().join("link")).unwrap();
    // Out of the root: a file whose bytes are not its path, the directory that holds it, and a
    // FIFO.
    let away = tempfile::tempdir().unwrap();
    std::fs::write(away.path().join("file"), "away").unwrap();
    let (to_file, to_dir) = (away.path().join("file"), away.path().to_owned());
    let to_fifo = away.path().join("fifo");
    mkfifo(&to_fifo);
    std::os::unix::fs::symlink(&to_file, dir.path().join("to_file")).unwrap();
    std::os::unix::fs::symlink(&to_dir, dir.path().join("to_dir")).unwrap();
    std::os::unix::fs::symlink(&to_fifo, dir.path().join("to_fifo")).unwrap();
    std::os::unix::fs::symlink("nothing", dir.path().join("to_nothing")).unwrap();
    let (send, listed) = mpsc::channel();
    let root = dir.path().to_owned();
    std::thread::spawn(move || send.send(files(&root)).unwrap());
    // Past the copy's bound and the 10 s of `REAP_BOUND`, with 20 s more: by then `files` has
    // killed a `cp` that does not end, and tried to reap it. A copy that fails drops `send`, and
    // the wait ends at once.
    let wait = COPY_BOUND + Duration::from_secs(30);
    let listed = listed.recv_timeout(wait);
    let mut listed = listed
        .unwrap_or_else(|error| panic!("files failed, or did not end within {wait:?}: {error}"));
    listed.sort();
    // A link's target, in the two forms of a path: as text, and a character for each byte.
    let target = |to: &Path| {
        let raw = latin1(to.as_os_str().as_encoded_bytes());
        format!("{}\n{raw}", to.display())
    };
    let expected = [
        ("fifo", String::new()),
        ("file", "bytes".to_owned()),
        ("link", target(Path::new("file"))),
        ("sub", String::new()),
        ("sub/inner", "inner".to_owned()),
        ("to_dir", target(&to_dir)),
        ("to_fifo", target(&to_fifo)),
        ("to_file", target(&to_file)),
        ("to_nothing", target(Path::new("nothing"))),
    ];
    assert_eq!(
        listed,
        expected.map(|(path, bytes)| (PathBuf::from(path), bytes))
    );

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("bin")).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = [dir.path().join("bin")]
        .into_iter()
        .chain(std::env::split_paths(&path));
    // A value of this run, so no path or message holds it.
    let token = RandomState::new().hash_one(std::process::id());
    let out = std::fs::File::create(dir.path().join("out")).unwrap();
    let err = std::fs::File::create(dir.path().join("err")).unwrap();
    let mut group = Group::new();
    let child = group.start(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_copy_ends_or_fails_in_time", "--nocapture"])
            .env(STAND_IN, dir.path())
            .env("PATH", std::env::join_paths(path).unwrap())
            // So a relative root is under `dir`. `TMPDIR` is the directory that holds `dir`, which
            // `tempfile` made absolute: the child's temporary directories go where this test's go,
            // whether `TMPDIR` was relative, empty or not set.
            .current_dir(dir.path())
            .env("TMPDIR", dir.path().parent().unwrap())
            // A backtrace would lengthen each panic that the child catches.
            .env("RUST_BACKTRACE", "0")
            .stdin(Stdio::piped())
            .stdout(out)
            .stderr(err),
    );
    // The token, and no end: the write end of the child's stdin stays in `child`, and closes when
    // `ended` reaps the child at its bound, or when `group` drops it. So a stand-in `cp` that reads
    // the child's stdin to its end runs until it is killed, or until this test ends.
    let input = child.stdin.as_mut().unwrap();
    input.write_all(format!("{token:x}\n").as_bytes()).unwrap();
    // The times that the child's waits allow add up to 138.15 s: the bounds of its six copies on
    // the real clock, 10 s four times, 3 s and 5 s, each with the 10 ms to its next look at `cp`;
    // and the 10 s of `REAP_BOUND` for the `cp` of each of its eight copies, and 10 s for `ps`,
    // each with the 10 ms of its last sleep. Its two copies on a scripted clock do not sleep
    // between their looks at `cp`. The 11.85 s left are for the child's start and its work between
    // its waits. Only this wait stops a copy that hangs. This wait and the kill of `group` after
    // it, at most 10 s, leave 10 s of the 170 s of the group's leader for the kill of the child to
    // end it, which is at once but for a child that waits in the kernel.
    let bound = Duration::from_secs(150);
    let status = ended(child, bound);
    // Before a check can fail: what the child left running does not outlive the test.
    drop(group);
    let out = std::fs::read_to_string(dir.path().join("out")).unwrap();
    let err = std::fs::read_to_string(dir.path().join("err")).unwrap();
    let logs = format!("stdout:\n{out}\nstderr:\n{err}");
    let status = status.unwrap_or_else(|| panic!("the child did not end within {bound:?}: {logs}"));
    assert!(status.success(), "{logs}");
    // A filter that names no test passes too.
    let done = dir.path().join("done").exists();
    assert!(done, "the child did not get to its end: {logs}");
    // The line that `cp` wrote to its stdout, with the value from its stdin, is in the child's
    // stdout file, and the line that it wrote to its stderr is in the child's stderr file.
    let read = out.contains(&format!("cp read {token:x}\n"));
    assert!(
        read,
        "cp did not read the child's stdin and write its stdout: {logs}"
    );
    let wrote = err.contains(&format!("cp wrote {token:x}\n"));
    assert!(wrote, "cp did not write the child's stderr: {logs}");
    // The guard of the copy whose `cp` the system reaped sent it no signal: a kill of an ID that
    // no process has fails, and the guard writes that kill. No other kill of the child fails. And
    // that guard, and only it, wrote that its `cp` is not a child of the child. Only a whole line
    // that a guard writes counts, with the ID of `cp` in it: a panic message names paths, which
    // can hold any text.
    let id = |cp: &str| !cp.is_empty() && cp.bytes().all(|byte| byte.is_ascii_digit());
    let killed = err.lines().filter(|line| {
        let rest = line.strip_prefix("the kill of cp ");
        rest.and_then(|rest| rest.split_once(": "))
            .is_some_and(|(cp, _)| id(cp))
    });
    assert_eq!(
        killed.count(),
        0,
        "a guard sent a signal to a cp that it had lost: {logs}"
    );
    let lost = err.lines().filter(|line| {
        let rest = line.strip_prefix("cp ");
        let cp = rest.and_then(|rest| rest.strip_suffix(" is not a child of this process"));
        cp.is_some_and(id)
    });
    assert_eq!(lost.count(), 1, "the guards that lost their cp: {logs}");
}

/// The child of `a_copy_ends_or_fails_in_time`.
fn past_the_bound(dir: &Path) {
    let cp = dir.join("bin").join("cp");
    let stand_in = |script: &str| {
        std::fs::write(&cp, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&cp, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // A root that is a link: the stand-in copies, and then changes the original. So a read
    // through the link finds the change, and a read of the copy does not.
    let original = dir.join("original");
    std::fs::create_dir(&original).unwrap();
    std::fs::write(original.join("file"), "copied").unwrap();
    // By the variable, so no character of the path is read by the shell.
    stand_in(&format!(
        "/bin/cp \"$@\" && echo changed > \"${STAND_IN}/original/file\""
    ));
    let linked = dir.join("linked");
    std::os::unix::fs::symlink(&original, &linked).unwrap();
    let listed = files_within(&linked, Duration::from_secs(10));
    assert_eq!(listed, [(PathBuf::from("file"), "copied".to_owned())]);
    let changed = std::fs::read_to_string(original.join("file")).unwrap();
    assert_eq!(
        changed, "changed\n",
        "the stand-in did not change the original"
    );
    // A root that starts with `-`, relative to the child's directory: to `cp`, a path and not an
    // option. And `cp` holds its stdin, stdout and stderr, and no other file of this process: not a
    // pipe or a socket whose close-on-exec is clear, as one that another thread makes on macOS is
    // until that thread sets the flag. The stand-in writes the number of each of its stdio that it
    // does not hold, which it looks at before it opens a file, as an open takes the lowest free
    // number. It looks by a copy of each (`9<&n`), as on macOS a look at `/dev/fd/n` failed with
    // `n` open, in 2 of 1333 runs at P=20. It writes the number of each planted file that it holds,
    // by a look at its type in `/dev/fd`: a look that fails there can hide a held file in a run,
    // but cannot fail a run with no defect. A marker file is at 3, the first file that the start
    // must close, when the caller of this test leaves 3 free (below). The stand-in knows it by its
    // identity, as a shell can have a file of its own there: it compares the marker's `/dev/fd/n`
    // with a file that it opens on the marker, also through `/dev/fd`, as on macOS a file there has
    // another device than at its path. The others are from 100 up, or lower under a low limit on
    // files ([`planted`]). And SIGPIPE is at its default in `cp`, though this process ignores it,
    // as std's runtime sets it: a `yes` that the stand-in starts, into a pipe that closes, ends by
    // that signal (128 + 13).
    std::fs::create_dir(dir.join("-root")).unwrap();
    std::fs::write(dir.join("-root").join("file"), "dashed").unwrap();
    // `cp` gets the signal mask of this thread, as with std's start. A caller of this test can
    // block SIGPIPE. So this thread unblocks it here.
    let mut pipe_signal = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: `sigemptyset` sets the set that `sigaddset` and `pthread_sigmask` then read.
    let unblocked = unsafe {
        libc::sigemptyset(pipe_signal.as_mut_ptr());
        libc::sigaddset(pipe_signal.as_mut_ptr(), libc::SIGPIPE);
        let set = pipe_signal.as_ptr();
        libc::pthread_sigmask(libc::SIG_UNBLOCK, set, std::ptr::null_mut())
    };
    assert_eq!(unblocked, 0, "the unblock of SIGPIPE");
    // Before the files below, which would take 3 if it is free. An open takes the lowest free
    // number, so the marker is at 3 when the caller of this test leaves 3 free, as `cargo test`,
    // `ci/stable.sh` and `ci/linux.sh` do; else it is at the first number after the caller's.
    let marker = dir.join("marker");
    std::fs::write(&marker, "").unwrap();
    let marker = OwnedFd::from(std::fs::File::open(&marker).unwrap());
    let low = marker.as_raw_fd();
    // F_SETFD with no flag clears close-on-exec, which std sets on each file that it opens.
    // SAFETY: the file is open while the call runs, and the call takes ints.
    let cleared = unsafe { libc::fcntl(low, libc::F_SETFD, 0) };
    assert_eq!(
        cleared,
        0,
        "close-on-exec on the marker: {}",
        std::io::Error::last_os_error()
    );
    let (reader, writer) = std::io::pipe().unwrap();
    let (socket, _peer) = UnixStream::pair().unwrap();
    let planted = planted([reader.as_fd(), writer.as_fd(), socket.as_fd()]);
    let numbers = planted.each_ref().map(AsRawFd::as_raw_fd);
    // By its type: two ends of a pipe, and a socket.
    let held = |(n, kind): (RawFd, &str)| {
        format!("[ {kind} /dev/fd/{n} ] && echo {n} >> \"${STAND_IN}/held\"; ")
    };
    let held: String = numbers
        .into_iter()
        .zip(["-p", "-p", "-S"])
        .map(held)
        .collect();
    // A file other than the marker's, which the stand-in opens on the marker.
    let other = if low == 8 { 7 } else { 8 };
    stand_in(&format!(
        "lost=; for n in 0 1 2; do true 9<&$n 2>/dev/null || lost=\"$lost $n\"; done; \
         printf %s \"$lost\" > \"${STAND_IN}/stdio\"; \
         : > \"${STAND_IN}/held\"; \
         [ /dev/fd/{low} -ef /dev/fd/{other} ] {other}< \"${STAND_IN}/marker\" \
           && echo {low} >> \"${STAND_IN}/held\"; \
         {held}\
         (yes; echo \"$?\" > \"${STAND_IN}/yes\") | head -c 1 > /dev/null; \
         exec /bin/cp \"$@\""
    ));
    let listed = files_within(Path::new("-root"), Duration::from_secs(10));
    drop((marker, planted));
    assert_eq!(listed, [(PathBuf::from("file"), "dashed".to_owned())]);
    let lost = std::fs::read_to_string(dir.join("stdio")).unwrap();
    assert_eq!(lost, "", "the stdio that cp did not hold");
    let held = std::fs::read_to_string(dir.join("held")).unwrap();
    let numbers = [&[low][..], &numbers].concat();
    assert_eq!(held, "", "the planted files {numbers:?} that cp held");
    let yes = std::fs::read_to_string(dir.join("yes")).unwrap();
    assert_eq!(
        yes, "141\n",
        "the status of a yes that cp started, into a pipe that closed"
    );
    let root = dir.join("root");
    // The hook does not write a panic that this test catches and checks. Its message can name a
    // path. A path can hold a line like one that a guard writes, and the parent counts those lines.
    let failure = |copy: &dyn Fn() -> Vec<(PathBuf, String)>| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let failed = std::panic::catch_unwind(AssertUnwindSafe(copy));
        std::panic::set_hook(hook);
        let failed = failed.expect_err("the copy ended");
        // A message with arguments is a `String`, and one without a `&str`.
        match failed.downcast::<String>() {
            Ok(message) => *message,
            Err(failed) => (*failed.downcast::<&str>().expect("a message")).to_owned(),
        }
    };
    stand_in("read -r line; echo \"cp read $line\"; echo \"cp wrote $line\" >&2; exit 1");
    let failed = failure(&|| files_within(&root, Duration::from_secs(10)));
    let root_shown = root.display();
    assert_eq!(failed, format!("cp -R -H -- {root_shown}: exit status: 1"));
    // It reads the child's stdin, which has no end while the parent runs, so it ends only when it
    // is killed: a copy that waits for it, and does not kill it, waits until the parent's wait
    // ends. By its path: the child's directory is not this test's, so a relative entry of `PATH`
    // would not find it.
    stand_in("exec /bin/cat");
    let message =
        |bound: Duration| format!("the copy of {root_shown} did not end within {bound:?}");
    // On a clock that this test scripts, the copy reads the time as it starts `cp`, and then before
    // each look at `cp`: at the start, 1 ms short of the bound, and at the bound. `cp` runs until
    // it is killed, so it is running at each look, and the copy kills it at the third and fails,
    // with four readings. A copy that waited past the bound would read a fifth, an hour on. Two
    // bounds: a deadline fixed at one of them reads the wrong number of times at the other, and
    // one with a part of a second reads the wrong number of times if the copy drops that part.
    // Between two looks the copy asks to sleep 10 ms, which this test notes and does not sleep.
    let (ms, hour) = (Duration::from_millis(1), Duration::from_secs(3_600));
    for bound in [Duration::from_millis(3_500), Duration::from_secs(5)] {
        let start = Instant::now();
        let script = [
            start,
            start,
            start + bound - ms,
            start + bound,
            start + bound + hour,
        ];
        let read = Cell::new(0);
        let clock = || {
            let at = script[read.get()];
            read.set(read.get() + 1);
            at
        };
        let slept = RefCell::new(Vec::new());
        let sleep = |asked| slept.borrow_mut().push(asked);
        let failed = failure(&|| files_timed(&root, bound, clock, sleep));
        assert_eq!(
            failed,
            message(bound),
            "the copy on a scripted clock, with a bound of {bound:?}"
        );
        let read = read.get();
        assert_eq!(
            read, 4,
            "the copy read its clock {read} times, with a bound of {bound:?}"
        );
        let slept = slept.into_inner();
        assert_eq!(
            slept,
            [Duration::from_millis(10); 2],
            "the copy asked to sleep {slept:?}, with a bound of {bound:?}"
        );
    }
    // On the real clock, with two bounds that go through `files_within`: one that gives the copy a
    // bound other than 3 s for 3 s, or other than 5 s for 5 s, fails with a message that names
    // that other bound. So a bound fixed at one of them fails at the other. Not before the bound:
    // the copy is late only once that much time has passed. How long the kill, the reap and the
    // panic take after that is not bounded here.
    for bound in [3, 5].map(Duration::from_secs) {
        let started = Instant::now();
        let failed = failure(&|| files_within(&root, bound));
        let took = started.elapsed();
        assert_eq!(
            failed,
            message(bound),
            "the copy on the real clock, with a bound of {bound:?}"
        );
        assert!(
            took >= bound,
            "the copy failed after {took:?}, with a bound of {bound:?}"
        );
    }
    // A `cp` that the system reaps, as this process ignores SIGCHLD while the copy runs: a look at
    // `cp` finds no child with its ID (`ECHILD`), as when another waiter of this process reaps it.
    // The copy fails with that error. Its guard sends no signal to that ID, which can be another
    // process's by then, and writes that `cp` is not a child of this process: the parent checks
    // its stderr for both. Only this test runs in this process, so the change of SIGCHLD reaches
    // no other test, and it is undone before `ps`, which this process reaps. A stand-in with no
    // subshell starts no process.
    stand_in("exit 0");
    // SAFETY: SIGCHLD and SIG_IGN are a valid signal and disposition.
    let before = unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    let failed = failure(&|| files_within(&root, Duration::from_secs(10)));
    // SAFETY: `before` is the disposition that the call above replaced.
    let undone = unsafe { libc::signal(libc::SIGCHLD, before) };
    assert!(
        before != libc::SIG_ERR && undone == libc::SIG_IGN,
        "the disposition of SIGCHLD"
    );
    let echild = std::io::Error::from_raw_os_error(libc::ECHILD);
    assert_eq!(
        failed,
        format!("a look at cp -R -H -- {root_shown}: {echild}"),
        "the copy of a cp that the system reaped"
    );
    // No child of this process is left, not even one that has ended and is not reaped: `ps` lists
    // that one too. By its path: macOS's search of `PATH` tries each directory with a new process,
    // and `ps` can list one that failed while the system still ends it.
    let listed = dir.join("ps");
    let mut ps = Command::new("/bin/ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .stdout(std::fs::File::create(&listed).unwrap())
        .spawn()
        .unwrap();
    let ps_id = ps.id().to_string();
    let read = ended(&mut ps, Duration::from_secs(10));
    assert!(read.expect("ps did not end within 10 s").success());
    let (listed, me) = (std::fs::read_to_string(listed).unwrap(), std::process::id());
    let me = me.to_string();
    let children: Vec<Vec<&str>> = listed
        .lines()
        .map(|line| line.split_whitespace().collect())
        .filter(|ids: &Vec<&str>| ids.get(1) == Some(&me.as_str()))
        .collect();
    // `ps` is the one child, and so the list is read right.
    assert_eq!(
        children,
        [[ps_id.as_str(), me.as_str()]],
        "a process that the child started is left"
    );
    std::fs::write(dir.join("done"), "").unwrap();
}

/// A copy of each of `files`, with close-on-exec clear. A pipe or a socket that another thread
/// makes on macOS is the same until that thread sets the flag. A process that this one starts
/// holds each copy, unless its start closes it. A shell can have its own files open from 3 up. So
/// the copies are made from file 100 up, or lower under a low limit on files. Bash puts its script
/// at the highest number below both the limit on files and 256, and closes a file that is open
/// there. So that number is held while the copies are made, and no copy is there. If a copy finds
/// no free number from its start, all the copies are made again from one number lower. A check of
/// a copy also checks its type.
fn planted<const N: usize>(files: [BorrowedFd<'_>; N]) -> [OwnedFd; N] {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: the call sets `limit`, which is read only when the call returns 0.
    let got = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) };
    let error = std::io::Error::last_os_error();
    assert_eq!(got, 0, "the limit on files: {error}");
    // SAFETY: the call returned 0, so it set `limit`.
    let script = unsafe { limit.assume_init() }
        .rlim_cur
        .min(256)
        .saturating_sub(1);
    let script = RawFd::try_from(script).unwrap();
    // A copy that is not at the script's number is closed now. If a file of the caller is at that
    // number, no copy can be there.
    let held = copy_from(files[0], script).filter(|held| held.as_raw_fd() == script);
    let mut from = script.saturating_sub(RawFd::try_from(N).unwrap()).min(100);
    loop {
        let copies = files.map(|file| copy_from(file, from));
        if copies.iter().all(Option::is_some) {
            drop(held);
            return copies.map(Option::unwrap);
        }
        assert!(from > 3, "no {N} free files other than file {script}");
        from -= 1;
    }
}

/// A copy of `file` at the lowest free number from `from` up, with close-on-exec clear, or `None`
/// when no number from there is free.
fn copy_from(file: BorrowedFd<'_>, from: RawFd) -> Option<OwnedFd> {
    // F_DUPFD, unlike F_DUPFD_CLOEXEC, clears close-on-exec on the copy.
    // SAFETY: `file` is open while the call runs, and the call takes ints.
    let copy = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, from) };
    let error = std::io::Error::last_os_error();
    if copy < from {
        let shown = file.as_raw_fd();
        assert_eq!(
            error.raw_os_error(),
            Some(libc::EMFILE),
            "the copy of file {shown}: {error}"
        );
        return None;
    }
    // SAFETY: the copy is a new file, which nothing else owns.
    Some(unsafe { OwnedFd::from_raw_fd(copy) })
}

/// A process group that this test owns, for one process that this test starts: its child, or a
/// `mkfifo`. That process, and each process that it starts, are in the group. Its leader is a
/// `sleep` of 170 s that this test starts first and reaps last: while the leader is not reaped, no
/// other group can have its ID, so a kill by that ID gets only this group. When it is dropped, also
/// in a panic, it kills each process in the group, and then reaps the process that it started and
/// the leader. So no process of the group is left running. A process that the started process did
/// not reap is a child of PID 1 once the started process ends. Only PID 1 can reap it, and if PID 1
/// does not, it stays as a zombie, which uses a slot of a limit on processes: in a container, start
/// an init as PID 1, as `docker run --init` does. If this test is killed from outside, the leader
/// is left for 170 s at most, a stand-in `cp` until the end of this test closes the child's stdin,
/// and the child until its waits end: with no defect in `files`, the times that they allow add up
/// to 138.15 s. On macOS, std makes the pipe of the child's stdin and only then sets close-on-exec
/// on its ends, so a process that the other test of this binary starts in between also holds the
/// write end: then the stand-in is left until that process ends too.
struct Group {
    leader: Child,
    child: Option<Child>,
}

impl Group {
    fn new() -> Self {
        let leader = Command::new("/bin/sleep")
            .arg("170")
            .process_group(0)
            .spawn();
        Group {
            leader: leader.unwrap(),
            child: None,
        }
    }

    /// Starts `command` in the group, as its child.
    fn start(&mut self, command: &mut Command) -> &mut Child {
        let id = i32::try_from(self.leader.id()).unwrap();
        self.child
            .insert(command.process_group(id).spawn().unwrap())
    }
}

impl Drop for Group {
    /// It does not panic, and each of its waits has an end: a panic in a drop during a panic would
    /// stop the whole test binary. When a kill fails, it writes that to stderr.
    fn drop(&mut self) {
        let group = format!("-{}", self.leader.id());
        let kill = Command::new("/bin/kill")
            .args(["-KILL", "--", &group])
            .spawn();
        // The leader is in the group, so a kill that works exits 0.
        let killed = kill.map(|mut kill| quietly_ended(&mut kill, Duration::from_secs(10)));
        if !matches!(killed, Ok(Some(status)) if status.success()) {
            let _ = writeln!(std::io::stderr(), "the kill of group {group}: {killed:?}");
        }
        for child in self.child.iter_mut().chain([&mut self.leader]) {
            let _ = child.kill();
            if quietly_ended(child, Duration::from_secs(10)).is_none() {
                let _ = writeln!(std::io::stderr(), "{} did not end", child.id());
            }
        }
    }
}

/// `child`'s status, once it ends within `bound`; at `bound`, it is killed and not waited for. It
/// does not panic: on an error, it does as for a `child` that does not end.
fn quietly_ended(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() < bound => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

/// `child`'s status, once it ends within `bound`; at `bound`, it is killed and reaped. A wait of
/// its own, not `files_within`'s, so a defect there fails this test and does not hang it.
fn ended(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if started.elapsed() >= bound {
            child.kill().unwrap();
            child.wait().unwrap();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
