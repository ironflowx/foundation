//! The waiting read of a run (D186): `GetRun` with `wait_seconds` appends nothing and reaches no
//! writer while it waits; a commit of another run leaves it waiting, and a fired timeout wakes
//! it; a drain ends its wait with the run as it is, and a commit before a drain or the wait's end
//! is in the answer; a key revoked or expired mid-wait is not answered the run, nor a ledger
//! fault; a ledger fault ends it as `Unavailable`; a fork wakes a read on its ended source.
//!
//! The barriers are readings of the engine's clock off the writer's thread: admission reads it
//! once (`lookup_key`), and a waiting read admits its key before its first read and after each
//! read. A test arms the clock after its setup, so it counts only the readings it means.

#[allow(dead_code, reason = "shared with tests/claims.rs, which uses the rest")]
mod claiming;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use claiming::{Fixture, Probe, T, fixture, log, receive};
use ironflowx_core::{ErrorKind, Scope, Secret, Timestamp};
use ironflowx_operations::FireLimit;
use ironflowx_proto::{
    Call, CreateKeyRequest, ForkRunRequest, GetRunRequest, OpError, Operations, PutFunctionRequest,
    RelabelRunRequest, RevokeKeyRequest, Run, RunStatus, StartRunRequest,
};

type Read = Result<Run, OpError>;

/// A read's answer, when it came, and how long after the waiting call was made.
type Answer = (Read, Instant, Duration);

impl Fixture {
    /// A key that holds `read` alone and expires an hour after `T`: its text and its ID.
    async fn reader(&self) -> (String, String) {
        let req = CreateKeyRequest {
            scopes: BTreeSet::from([Scope::Read]),
            expires_at: Some(Timestamp::from_millis(T + 3_600_000)),
            ..CreateKeyRequest::default()
        };
        let created = self.engine.create_key(&self.admin, req).await.unwrap();
        let key = created.key.expose().to_owned();
        (key, created.info.key_id.to_string())
    }

    /// `key`'s read of `run_id`, having seen its journal length now and waiting up to `wait`
    /// seconds, on a task of its own: its answer, when it came, and how long after the call.
    async fn spawn_read(
        &self,
        key: &str,
        run_id: &str,
        wait: u32,
    ) -> tokio::task::JoinHandle<Answer> {
        let seen = self.read(run_id).await.journal_length;
        let (engine, cx) = (
            self.engine.clone(),
            Call::with_key(Secret::new(key.to_owned())),
        );
        let req = GetRunRequest {
            run_id: run_id.to_owned(),
            seen_journal_length: Some(seen),
            wait_seconds: Some(wait),
        };
        tokio::spawn(async move {
            let called = Instant::now();
            let read = engine.get_run(&cx, req).await;
            let at = Instant::now();
            (read, at, at - called)
        })
    }

    async fn read(&self, run_id: &str) -> Run {
        let req = GetRunRequest {
            run_id: run_id.to_owned(),
            ..GetRunRequest::default()
        };
        self.engine.get_run(&self.admin, req).await.unwrap()
    }
}

/// A waiting read that nothing changes waits its whole wait: it appends nothing, never reaches the
/// writer, and reads once at its start and once at its end, not on a tick between. It answers the
/// run as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_waiting_read_appends_nothing_and_does_not_poll() {
    let clock = Probe::at(T);
    let f = fixture(clock.clone()).await;
    let run_id = f.start().await;
    let (reader, _) = f.reader().await;
    let before_run = f.read(&run_id).await;
    let ledger = f.ledger_dir().await;
    let (before, writer) = (log(&ledger), clock.writer_readings());
    let readings = clock.tell_others();
    let sent = Instant::now();
    let read = f.spawn_read(&reader, &run_id, 6).await;
    let (read, at, _) = read.await.unwrap();
    assert_eq!(read, Ok(before_run));
    // It waited 6 s, past a 5 s tick, and no longer.
    let waited = at - sent;
    assert!(Duration::from_secs(6) <= waited, "{waited:?}");
    assert!(waited < Duration::from_secs(7), "{waited:?}");
    assert_eq!(clock.writer_readings(), writer, "a read reached the writer");
    // The plain read of the journal length, then the wait's admission, and one admission after
    // each of its two reads.
    assert_eq!(readings.try_iter().count(), 1 + 1 + 2);
    assert!(log(&ledger) == before, "the log changed");
    f.close().await;
}

/// A drain ends a waiting read at once with the run as it is, not `Unavailable`; a read that waits
/// sent after the drain reads once and answers at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_ends_a_waiting_read_with_the_run() {
    let clock = Probe::at(T);
    let f = fixture(clock.clone()).await;
    let run_id = f.start().await;
    let (reader, _) = f.reader().await;
    let run = f.read(&run_id).await;
    let readings = clock.tell_others();
    let read = f.spawn_read(&reader, &run_id, 20).await;
    // The plain read; then the wait's admission, its read and the admission after it: it found
    // the run unchanged and waits.
    receive(&readings, 3);
    let drained = Instant::now();
    f.engine.begin_drain();
    let (read, at, _) = read.await.unwrap();
    assert_eq!(read, Ok(run.clone()));
    assert!(at - drained < Duration::from_secs(1), "{:?}", at - drained);
    let readings = clock.tell_others();
    let sent = Instant::now();
    let (read, at, _) = f.spawn_read(&reader, &run_id, 20).await.await.unwrap();
    assert_eq!(read, Ok(run));
    assert!(at - sent < Duration::from_secs(1), "{:?}", at - sent);
    // The plain read's admission, then the wait's, and one after its one read.
    assert_eq!(readings.try_iter().count(), 1 + 1 + 1);
    f.close().await;
}

/// A commit folded while a waiting read admits its key after a read, the drain or the wait's end
/// coming after it, is in the answer: the read that answers an ended wait comes after its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_before_the_end_of_a_wait_is_in_its_answer() {
    for drained in [true, false] {
        let clock = Probe::at(T);
        let f = fixture(clock.clone()).await;
        let run_id = f.start().await;
        let (reader, _) = f.reader().await;
        let before = f.read(&run_id).await;
        // The plain read's admission and the wait's pass; the admission after its read stops.
        let (reached, go) = clock.stop_other(2);
        let read = f.spawn_read(&reader, &run_id, 1).await;
        reached.recv_timeout(Duration::from_secs(10)).unwrap();
        // The wait began before the barrier, so a whole wait from here is past its end.
        let held = Instant::now();
        let req = RelabelRunRequest {
            run_id: run_id.clone(),
            code: "v2".into(),
            ..RelabelRunRequest::default()
        };
        // As the embedder, which admits with no key and so reads no clock.
        let embedder = f.engine.embedder_call("test").unwrap();
        f.engine.relabel_run(&embedder, req).await.unwrap();
        if drained {
            f.engine.begin_drain();
        } else {
            tokio::time::sleep(Duration::from_secs(1).saturating_sub(held.elapsed())).await;
        }
        go.send(()).unwrap();
        let (read, _, _) = read.await.unwrap();
        let run = read.unwrap();
        assert_eq!(
            (run.code.as_str(), run.journal_length),
            ("v2", before.journal_length + 1),
            "drained: {drained}"
        );
        f.close().await;
    }
}

/// A key revoked, or expired, while its read waits is not answered the run when a commit wakes
/// the read, whether the commit leaves its run unchanged or changes it: the key is admitted again
/// after each read, and refused, at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_revoked_or_expired_mid_wait_is_not_answered_the_run() {
    for (revoked, relabelled) in [(true, false), (false, false), (true, true), (false, true)] {
        let clock = Probe::at(T);
        let f = fixture(clock.clone()).await;
        let run_id = f.start().await;
        let (reader, reader_id) = f.reader().await;
        let readings = clock.tell_others();
        let read = f.spawn_read(&reader, &run_id, 20).await;
        receive(&readings, 3);
        if revoked {
            let req = RevokeKeyRequest { key_id: reader_id };
            f.engine.revoke_key(&f.admin, req).await.unwrap();
        } else {
            clock.set(T + 3_600_000);
        }
        let committed = Instant::now();
        if relabelled {
            // Its own run changes, under another credential.
            let embedder = f.engine.embedder_call("test").unwrap();
            let req = RelabelRunRequest {
                run_id: run_id.clone(),
                code: "v2".into(),
                ..RelabelRunRequest::default()
            };
            f.engine.relabel_run(&embedder, req).await.unwrap();
        } else {
            // A commit of another run's: it wakes the read, which finds its run unchanged.
            f.start().await;
        }
        let (read, at, took) = tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .expect("the read answers")
            .unwrap();
        let case = format!("revoked: {revoked}, relabelled: {relabelled}");
        // One answer for every invalid key (D30).
        let refused = OpError {
            kind: ErrorKind::Unauthenticated,
            message: "invalid API key".into(),
            hint: None,
            reason: None,
        };
        assert_eq!(read, Err(refused), "{case}: refused as any invalid key");
        // This does not order the answer after the fold: a read that answered between `committed`
        // and the fold would pass. The wait sleeps on the ledger's `Changes`: on a healthy ledger
        // they wake it for a commit only after its fold, and a failed ledger wakes it at once
        // (the cell's `changes_resolve_at_a_commit_and_a_failure_and_never_after_a_close`). The
        // idle read shows it does not poll within a 6 s wait.
        assert!(at >= committed, "{case}: answered before the commit");
        // Woken by the commit, made just after the call: not answered at its 20 s wait's end.
        assert!(
            took < Duration::from_secs(4),
            "{case}: answered in {took:?}"
        );
        f.close().await;
    }
}

/// A read that waits on an ended run waits too, since a fork still adds an entry to its journal:
/// it answers the source one entry longer, at the fork's commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_wakes_a_read_waiting_on_its_ended_source() {
    let clock = Probe::at(T);
    let f = fixture(clock.clone()).await;
    let put = PutFunctionRequest {
        name: "timed".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        ..PutFunctionRequest::default()
    };
    f.engine.put_function(&f.admin, put).await.unwrap();
    let req = StartRunRequest {
        function: "timed".into(),
        ..StartRunRequest::default()
    };
    let started = f.engine.start_run(&f.admin, req).await.unwrap();
    let run_id = started.run_id.to_string();
    clock.set(T + 60_000);
    let fired = f.engine.fire_due(FireLimit::MAX).await.unwrap();
    assert_eq!(fired.fired, 1, "{fired:?}");
    let (reader, _) = f.reader().await;
    let before = f.read(&run_id).await;
    assert_eq!(before.status, RunStatus::Failed);
    let readings = clock.tell_others();
    let read = f.spawn_read(&reader, &run_id, 20).await;
    // The plain read; then the wait's admission, its read and the admission after it: it found
    // the ended run unchanged and waits.
    receive(&readings, 3);
    let embedder = f.engine.embedder_call("test").unwrap();
    let req = ForkRunRequest {
        run_id: run_id.clone(),
        from_step: 1,
        ..ForkRunRequest::default()
    };
    f.engine.fork_run(&embedder, req).await.unwrap();
    let (read, _, took) = tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("the read answers")
        .unwrap();
    // As it was, failed with its error, but for the fork's entry.
    let journal_length = before.journal_length + 1;
    assert_eq!(
        read,
        Ok(Run {
            journal_length,
            ..before
        }),
        "the source, one entry longer"
    );
    // Woken by the fork, made just after the call: not answered at its 20 s wait's end.
    assert!(took < Duration::from_secs(4), "answered in {took:?}");
    f.close().await;
}

/// A ledger fault ends a waiting read as `Unavailable` within 1 s; for a key revoked while it
/// waited, as `Unauthenticated`, since the key is admitted again before the read's error answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ledger_fault_ends_a_waiting_read() {
    for revoked in [false, true] {
        let clock = Probe::at(T);
        let f = fixture(clock.clone()).await;
        let run_id = f.start().await;
        let (reader, reader_id) = f.reader().await;
        let readings = clock.tell_others();
        let read = f.spawn_read(&reader, &run_id, 20).await;
        receive(&readings, 3);
        if revoked {
            let req = RevokeKeyRequest { key_id: reader_id };
            f.engine.revoke_key(&f.admin, req).await.unwrap();
        }
        f.fail_next_start().await;
        let faulted = f.engine.faulted();
        let req = StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        };
        // Acknowledged, then its fold fails.
        f.engine.start_run(&f.admin, req).await.unwrap();
        faulted.await;
        let at_fault = Instant::now();
        let (read, at, _) = read.await.unwrap();
        let kind = read.map(|_| ()).map_err(|e| e.kind);
        let expected = if revoked {
            ErrorKind::Unauthenticated
        } else {
            ErrorKind::Unavailable
        };
        assert_eq!(kind, Err(expected), "revoked: {revoked}");
        assert!(
            at - at_fault < Duration::from_secs(1),
            "{:?}",
            at - at_fault
        );
        f.close().await;
    }
}

/// A commit of another run wakes a waiting read, which reads, finds its run unchanged and waits
/// on: held at the admission after that read while its own run is relabelled and folded, it then
/// answers the relabelled run, woken by that commit, not at the end of its wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_of_another_run_leaves_the_read_waiting() {
    let clock = Probe::at(T);
    let f = fixture(clock.clone()).await;
    let run_id = f.start().await;
    let (reader, _) = f.reader().await;
    let before = f.read(&run_id).await;
    // The embedder admits with no key and so reads no clock: only the reader's admissions count.
    let embedder = f.engine.embedder_call("test").unwrap();
    let readings = clock.tell_others();
    // Armed before the read is sent, since a reading is told before it counts down: the plain
    // read's admission, the wait's and the one after its first read pass; the reader's next stops.
    let (reached, go) = clock.stop_other(3);
    let sent = Instant::now();
    let read = f.spawn_read(&reader, &run_id, 20).await;
    receive(&readings, 3);
    let other = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    f.engine.start_run(&embedder, other).await.unwrap();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let req = RelabelRunRequest {
        run_id: run_id.clone(),
        code: "v2".into(),
        ..RelabelRunRequest::default()
    };
    f.engine.relabel_run(&embedder, req).await.unwrap();
    // Folded before the read goes on, so only a wake by its commit answers it soon.
    let plain = GetRunRequest {
        run_id: run_id.clone(),
        ..GetRunRequest::default()
    };
    let folded = f.engine.get_run(&embedder, plain).await.unwrap();
    assert_eq!(folded.code, "v2");
    let released = Instant::now();
    go.send(()).unwrap();
    let (read, at, _) = read.await.unwrap();
    let run = read.unwrap();
    assert_eq!(
        (run.code.as_str(), run.journal_length),
        ("v2", before.journal_length + 1)
    );
    assert!(
        at - released < Duration::from_secs(4),
        "{:?}",
        at - released
    );
    // And well before its 20 s wait ends, however long the barrier held it.
    assert!(at - sent < Duration::from_secs(10), "{:?}", at - sent);
    f.close().await;
}

/// A run timeout the engine fires, with no executor acting, wakes a read waiting on the run: it
/// answers the failed run, its journal one entry longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fired_run_timeout_wakes_a_waiting_read() {
    let clock = Probe::at(T);
    let f = fixture(clock.clone()).await;
    let put = PutFunctionRequest {
        name: "timed".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        ..PutFunctionRequest::default()
    };
    f.engine.put_function(&f.admin, put).await.unwrap();
    let req = StartRunRequest {
        function: "timed".into(),
        ..StartRunRequest::default()
    };
    let started = f.engine.start_run(&f.admin, req).await.unwrap();
    let run_id = started.run_id.to_string();
    let (reader, _) = f.reader().await;
    let before = f.read(&run_id).await;
    let readings = clock.tell_others();
    let sent = Instant::now();
    let read = f.spawn_read(&reader, &run_id, 20).await;
    receive(&readings, 3);
    clock.set(T + 60_000);
    let fired = f.engine.fire_due(FireLimit::MAX).await.unwrap();
    assert_eq!(fired.fired, 1, "{fired:?}");
    let (read, at, _) = read.await.unwrap();
    let run = read.unwrap();
    assert_eq!(
        (run.status, run.journal_length),
        (RunStatus::Failed, before.journal_length + 1)
    );
    assert!(at - sent < Duration::from_secs(4), "{:?}", at - sent);
    f.close().await;
}
