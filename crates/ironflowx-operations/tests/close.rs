use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::Poll;
use std::time::Duration;

use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::{Engine, EngineError, HostClock};
use ironflowx_proto::{CreateKeyRequest, Operations};
use tokio::sync::oneshot;
use tokio::time::timeout;

type AtWrite = (oneshot::Sender<()>, mpsc::Receiver<()>);

#[derive(Clone, Default)]
struct ParkWrite(Arc<Mutex<Option<AtWrite>>>);

impl Clock for ParkWrite {
    fn now(&self) -> Timestamp {
        let at_write = self.0.lock().unwrap().take();
        if let Some((reached, resume)) = at_write {
            let _ = reached.send(());
            let _ = resume.recv();
        }
        HostClock.now()
    }
}

impl ParkWrite {
    async fn cancel_key_write(&self, engine: &Engine) -> mpsc::Sender<()> {
        let call = engine.embedder_call("parked-write").unwrap();
        let (reached, entered) = oneshot::channel();
        let (resume, parked) = mpsc::channel();
        *self.0.lock().unwrap() = Some((reached, parked));

        let mut key = Box::pin(engine.create_key(&call, CreateKeyRequest::default()));
        tokio::select! {
            reached = timeout(Duration::from_secs(5), entered) => reached.unwrap().unwrap(),
            _ = &mut key => panic!("key write finished without parking inside the transaction"),
        }
        drop(key);
        resume
    }
}

#[tokio::test]
async fn cancelled_key_write_holds_the_directory_lock() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ParkWrite::default();
    let engine = Engine::open(dir.path(), clock.clone(), None)
        .await
        .unwrap()
        .engine;
    let resume = clock.cancel_key_write(&engine).await;
    drop(engine);

    let locked = Engine::open(dir.path(), HostClock, None).await;
    assert!(matches!(locked, Err(EngineError::Locked)));
    resume.send(()).unwrap();

    let reopened = timeout(Duration::from_secs(5), async {
        loop {
            match Engine::open(dir.path(), HostClock, None).await {
                Err(EngineError::Locked) => tokio::task::yield_now().await,
                result => break result.unwrap(),
            }
        }
    })
    .await
    .expect("the key job released the root");
    reopened.engine.close().await;
}

#[test]
fn close_waits_for_a_cancelled_key_write() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(2)
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let clock = ParkWrite::default();
        let engine = Engine::open(dir.path(), clock.clone(), None)
            .await
            .unwrap()
            .engine;
        let resume = clock.cancel_key_write(&engine).await;

        let mut close = Box::pin(engine.close());
        assert!(poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx).is_pending())).await);
        // The parked key write occupies one blocking thread. Close queued the ledger join
        // first, so this job can finish on the only other thread only after the ledger joins.
        timeout(Duration::from_secs(5), tokio::task::spawn_blocking(|| {}))
            .await
            .unwrap()
            .unwrap();
        assert!(poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx).is_pending())).await);
        // A close that did not wait for the key write has queued the drop of its last parts by
        // now. This job finishes on the same thread only after that drop.
        timeout(Duration::from_secs(5), tokio::task::spawn_blocking(|| {}))
            .await
            .unwrap()
            .unwrap();
        assert!(
            poll_fn(|cx| Poll::Ready(close.as_mut().poll(cx).is_pending())).await,
            "close waits for the cancelled key write"
        );

        resume.send(()).unwrap();
        timeout(Duration::from_secs(5), close).await.unwrap();
        Engine::open(dir.path(), HostClock, None)
            .await
            .unwrap()
            .engine
            .close()
            .await;
    });
}

/// A clock whose last copy panics as it drops, once armed: the engine's, which close drops.
#[derive(Clone)]
struct PanicsLast {
    armed: Arc<AtomicBool>,
    copies: Arc<()>,
}

impl Clock for PanicsLast {
    fn now(&self) -> Timestamp {
        HostClock.now()
    }
}

impl Drop for PanicsLast {
    fn drop(&mut self) {
        if Arc::strong_count(&self.copies) == 1 && self.armed.load(Ordering::SeqCst) {
            panic!("the clock's last copy drops");
        }
    }
}

/// A panic as close drops the engine's last parts reaches the caller of close, and the root is
/// released all the same.
#[tokio::test]
async fn a_panic_as_close_drops_the_engine_reaches_its_caller() {
    let dir = tempfile::tempdir().unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let clock = PanicsLast {
        armed: armed.clone(),
        copies: Arc::new(()),
    };
    let engine = Engine::open(dir.path(), clock, None).await.unwrap().engine;
    armed.store(true, Ordering::SeqCst);
    let closed = tokio::spawn(engine.close()).await;
    let panic = closed.expect_err("close passes on the panic").into_panic();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"the clock's last copy drops"),
        "close passes on the clock's own panic"
    );
    Engine::open(dir.path(), HostClock, None)
        .await
        .expect("the root is released")
        .engine
        .close()
        .await;
}
