//! A clock that counts and can hold its readings, for tests of the timer driver.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ironflowx_core::{Clock, Timestamp};
use tokio::sync::watch;
use tokio::time::timeout;

const WATCHDOG: Duration = Duration::from_secs(10);

/// A clock that counts its readings: off the ledger writer's thread, the driver's among them, and
/// on it, one for each submission the writer decides. It can hold one reading off the writer's
/// thread until the test lets it go.
#[derive(Clone)]
pub struct Counted<C> {
    clock: C,
    off_writer: Arc<watch::Sender<usize>>,
    on_writer: Arc<AtomicUsize>,
    hold: Arc<Mutex<Option<Hold>>>,
    marked: Arc<Mutex<Option<Mark>>>,
}

/// Which reading off the writer's thread to time, and where to send its instant.
struct Mark {
    reading: usize,
    tell: tokio::sync::oneshot::Sender<Instant>,
}

/// Which reading off the writer's thread to hold; it says it is there, then waits to be let go.
pub struct Hold {
    reading: usize,
    reached: tokio::sync::oneshot::Sender<()>,
    go: mpsc::Receiver<()>,
}

impl<C> Counted<C> {
    pub fn new(clock: C) -> Self {
        Self {
            clock,
            off_writer: Arc::new(watch::channel(0).0),
            on_writer: Arc::default(),
            hold: Arc::default(),
            marked: Arc::default(),
        }
    }

    /// The instant of reading `reading` off the writer's thread, taken in that reading, so a
    /// test that reads it later does not time its own wake.
    pub fn instant_of(&self, reading: usize) -> tokio::sync::oneshot::Receiver<Instant> {
        let (tell, told) = tokio::sync::oneshot::channel();
        *self.marked.lock().unwrap() = Some(Mark { reading, tell });
        told
    }

    /// Holds reading `reading` off the writer's thread: the receiver resolves once it is held, and
    /// the sender lets it go.
    pub fn hold(&self, reading: usize) -> (tokio::sync::oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (reached, held) = tokio::sync::oneshot::channel();
        let (release, go) = mpsc::channel();
        *self.hold.lock().unwrap() = Some(Hold {
            reading,
            reached,
            go,
        });
        (held, release)
    }

    pub fn off_writer(&self) -> usize {
        *self.off_writer.borrow()
    }

    pub fn on_writer(&self) -> usize {
        self.on_writer.load(Ordering::SeqCst)
    }

    /// Waits until the readings off the writer's thread reach `count`.
    pub async fn read_off_writer(&self, count: usize) {
        self.read_off_writer_within(count, WATCHDOG).await;
    }

    /// Waits until the readings off the writer's thread reach `count`, for at most `within`.
    pub async fn read_off_writer_within(&self, count: usize, within: Duration) {
        let mut rx = self.off_writer.subscribe();
        timeout(within, rx.wait_for(|n| *n >= count))
            .await
            .expect("the readings came")
            .unwrap();
    }
}

impl<C: Clock> Clock for Counted<C> {
    fn now(&self) -> Timestamp {
        if std::thread::current().name() == Some("ironflowx-ledger-writer") {
            self.on_writer.fetch_add(1, Ordering::SeqCst);
        } else {
            let at = Instant::now();
            self.off_writer.send_modify(|n| *n += 1);
            let reading = *self.off_writer.borrow();
            let mut marked = self.marked.lock().unwrap();
            if marked.as_ref().is_some_and(|m| m.reading == reading) {
                let _ = marked.take().unwrap().tell.send(at);
            }
            drop(marked);
            let mut hold = self.hold.lock().unwrap();
            if hold.as_ref().is_some_and(|h| h.reading == reading) {
                let Hold { reached, go, .. } = hold.take().unwrap();
                drop(hold);
                reached.send(()).unwrap();
                go.recv().unwrap();
            }
        }
        self.clock.now()
    }
}
