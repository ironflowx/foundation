//! `Engine::close` lets the thread that awaits it run while the control plane's connection closes,
//! and closes that connection before it releases the root. Its own test binary, since the fault
//! hook is process-wide.
//!
//! The barrier: the control plane's close, held by the hook until the test's thread releases it.

use std::cell::Cell;
use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::sync::{Mutex, mpsc};
use std::thread::{self, ThreadId};
use std::time::Duration;

use ironflowx_cell::{FaultPoint, set_fault_hook};
use ironflowx_operations::{Engine, HostClock};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// How long the hook holds the control plane's close for the test's release.
const HOLD: Duration = Duration::from_secs(20);

/// What the hook saw at the control plane's close.
struct Seen {
    /// The thread the connection closes on.
    thread: ThreadId,
    /// Whether a second lock of the root's lock file would block: the engine still holds the root.
    root_held: bool,
}

/// The hook's part, set by the test before it closes the engine.
struct Armed {
    root: PathBuf,
    seen: oneshot::Sender<Seen>,
    release: mpsc::Receiver<()>,
    /// Whether the test's release came while the hook held the close.
    released: oneshot::Sender<bool>,
}

static ARMED: Mutex<Option<Armed>> = Mutex::new(None);

/// Once armed, at the control plane's close: tells the test the thread and whether the root is
/// still held, then holds the close until the test releases it, at most `HOLD`, and tells the
/// test whether it did.
fn hold_the_close(point: FaultPoint) {
    if point != FaultPoint::ControlPlaneClosing {
        return;
    }
    let Some(armed) = ARMED.lock().unwrap().take() else {
        return;
    };
    let lock = File::open(armed.root.join("engine.lock")).unwrap();
    let root_held = matches!(lock.try_lock(), Err(TryLockError::WouldBlock));
    drop(lock);
    let _ = armed.seen.send(Seen {
        thread: thread::current().id(),
        root_held,
    });
    let released = armed.release.recv_timeout(HOLD).is_ok();
    let _ = armed.released.send(released);
}

/// On a current-thread runtime, whose one thread awaits close: the control plane's connection
/// closes on another thread, while the root is held; the awaiting thread runs meanwhile, and close
/// returns only after.
#[test]
fn close_lets_its_thread_run_while_the_control_plane_closes() {
    set_fault_hook(hold_the_close);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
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
            release: held,
            released,
        });
        let returned = Cell::new(false);
        let close = async {
            engine.close().await;
            returned.set(true);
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
        let released = timeout(Duration::from_secs(30), hook_ended)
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
        Engine::open(dir.path(), HostClock, None)
            .await
            .expect("the root is free once close returns")
            .engine
            .close()
            .await;
    });
}
