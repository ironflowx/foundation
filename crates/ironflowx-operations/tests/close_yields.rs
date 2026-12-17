//! `Engine::close` lets the thread that awaits it run while the control plane's connection closes,
//! and closes that connection before it releases the root, also when the close is dropped part
//! way. Its own test binary, since the fault hook is process-wide; its tests take turns.
//!
//! The barriers: the control plane's close, held by the hook until the test's thread releases it;
//! and the ledger writer's append, held so that a close waits for the ledger.

use std::cell::Cell;
use std::fs::{File, TryLockError};
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::task::Poll;
use std::thread::{self, ThreadId};
use std::time::Duration;

use ironflowx_cell::{FaultPoint, set_fault_hook};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{EmitRequest, Operations};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// How long the hook holds a close or an append for the test's release.
const HOLD: Duration = Duration::from_secs(20);
/// How long the test waits for the end of a hold: `HOLD` and 10 s for a loaded machine, so that a
/// hold the test did not release ends first and the test fails with the hook's answer.
const HOLD_ENDS: Duration = HOLD.saturating_add(Duration::from_secs(10));

/// What the hook saw at the control plane's close.
struct Seen {
    /// The thread the connection closes on.
    thread: ThreadId,
    /// Whether a second lock of the root's lock file would block: the engine still holds the root.
    root_held: bool,
}

/// The hook's part at the control plane's close, set by the test before it closes the engine.
struct Armed {
    root: PathBuf,
    seen: oneshot::Sender<Seen>,
    /// If set, the hook holds the close until the test releases it, and tells whether it did.
    hold: Option<(mpsc::Receiver<()>, oneshot::Sender<bool>)>,
}

static ARMED: Mutex<Option<Armed>> = Mutex::new(None);
type AtAppend = (
    oneshot::Sender<()>,
    mpsc::Receiver<()>,
    oneshot::Sender<bool>,
);
/// If set, the writer's next append tells the test it is there, then waits for its release and
/// tells whether it got it.
static AT_APPEND: Mutex<Option<AtAppend>> = Mutex::new(None);
static TURN: Mutex<()> = Mutex::new(());

/// Once armed, at the control plane's close: tells the test the thread and whether the root is
/// still held, then, if asked, holds the close until the test releases it, at most `HOLD`, and
/// tells the test whether it did. Once armed, holds the writer's append the same way.
fn hook(point: FaultPoint) {
    match point {
        FaultPoint::ControlPlaneClosing => {
            let Some(armed) = ARMED.lock().unwrap().take() else {
                return;
            };
            let _ = armed.seen.send(Seen {
                thread: thread::current().id(),
                root_held: root_held(&armed.root),
            });
            if let Some((release, released)) = armed.hold {
                let _ = released.send(release.recv_timeout(HOLD).is_ok());
            }
        }
        FaultPoint::BeforeAppend => {
            let Some((reached, go, went)) = AT_APPEND.lock().unwrap().take() else {
                return;
            };
            let _ = reached.send(());
            let _ = went.send(go.recv_timeout(HOLD).is_ok());
        }
        _ => {}
    }
}

/// Whether a second lock of `root`'s lock file would block. A lock it takes goes at once.
fn root_held(root: &Path) -> bool {
    let lock = File::open(root.join("engine.lock")).unwrap();
    match lock.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => panic!("the root's lock file: {e}"),
    }
}

/// One test at a time, with the hook set.
fn turn() -> MutexGuard<'static, ()> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    set_fault_hook(hook);
    turn
}

fn current_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

/// On a current-thread runtime, whose one thread awaits close: the control plane's connection
/// closes on another thread, while the root is held; the awaiting thread runs meanwhile, and close
/// returns only after, with the root free.
#[test]
fn close_lets_its_thread_run_while_the_control_plane_closes() {
    let _turn = turn();
    current_thread().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path(), HostClock, None)
            .await
            .unwrap()
            .engine;
        let (seen, at_close) = oneshot::channel();
        let (release, held) = mpsc::channel();
        let (released, hook_ended) = oneshot::channel();
        *ARMED.lock().unwrap() = Some(Armed {
            root: dir.path().to_owned(),
            seen,
            hold: Some((held, released)),
        });
        let returned = Cell::new(false);
        let root_free = Cell::new(false);
        let close = async {
            engine.close().await;
            returned.set(true);
            // With no wait between: the root is free as close returns.
            root_free.set(!root_held(dir.path()));
        };
        // Only this thread can release the hook, so it does so only if close lets it run.
        let release = async {
            let seen = at_close.await.expect("the hook tells what it saw");
            let returned_first = returned.get();
            let _ = release.send(());
            (seen, returned_first)
        };
        let ((), checked) = tokio::join!(close, timeout(Duration::from_secs(30), release));
        let (seen, returned_first) = checked.expect("close reaches the control plane's close");
        let released = timeout(HOLD_ENDS, hook_ended)
            .await
            .expect("the hook ends")
            .expect("the hook tells whether it was released");
        assert_ne!(
            seen.thread,
            thread::current().id(),
            "the control plane closes on the thread that awaits close"
        );
        assert!(
            released,
            "close holds its thread while the control plane closes"
        );
        assert!(
            !returned_first,
            "close returned before the control plane closed"
        );
        assert!(
            seen.root_held,
            "the root is released before the control plane closes"
        );
        assert!(root_free.get(), "the root is held after close returns");
        Engine::open(dir.path(), HostClock, None)
            .await
            .expect("the root is free once close returns")
            .engine
            .close()
            .await;
    });
}

/// A close dropped while it waits for the ledger drops the engine's other parts as the engine's
/// drop does: the control plane's connection closes while the root is still held.
#[test]
fn a_dropped_close_closes_the_control_plane_before_it_releases_the_root() {
    let _turn = turn();
    let dir = tempfile::tempdir().unwrap();
    let runtime = current_thread();
    runtime.block_on(async {
        let engine = Engine::open(dir.path(), HostClock, None)
            .await
            .unwrap()
            .engine;
        let (reached, at_append) = oneshot::channel();
        let (go, held) = mpsc::channel();
        let (went, append_ended) = oneshot::channel();
        *AT_APPEND.lock().unwrap() = Some((reached, held, went));
        let call = engine.embedder_call("close-test").unwrap();
        let req = EmitRequest {
            content_type: None,
            name: "a.held".into(),
            data: None,
            metadata: None,
            version: None,
            idempotency_key: None,
        };
        {
            let mut emit = pin!(engine.emit(&call, req));
            tokio::select! {
                reached = timeout(Duration::from_secs(10), at_append) => {
                    reached.expect("the writer reaches its append").unwrap();
                }
                _ = &mut emit => panic!("the emit was answered before its append"),
            }
        }
        // The emit is dropped; its append still holds the writer, so the ledger's join waits.
        let mut close = Box::pin(engine.close());
        assert!(poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx).is_pending())).await);
        let (seen, at_close) = oneshot::channel();
        *ARMED.lock().unwrap() = Some(Armed {
            root: dir.path().to_owned(),
            seen,
            hold: None,
        });
        drop(close);
        let seen = timeout(Duration::from_secs(10), at_close).await;
        let _ = go.send(());
        let seen = seen
            .expect("the dropped close closes the control plane")
            .expect("the hook tells what it saw");
        let went = timeout(HOLD_ENDS, append_ended)
            .await
            .expect("the append ends")
            .expect("the hook tells whether it was released");
        assert!(
            went,
            "the writer held its append until the test released it"
        );
        assert!(
            seen.root_held,
            "a dropped close releases the root before the control plane closes"
        );
    });
    // The runtime's drop waits for the ledger's join, which the released writer lets end.
    drop(runtime);
    current_thread().block_on(async {
        Engine::open(dir.path(), HostClock, None)
            .await
            .expect("the root is free once the dropped close has ended")
            .engine
            .close()
            .await;
    });
}
