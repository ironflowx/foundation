//! Run timeouts at the engine and through the door. A fire ends a queued run and a held one once,
//! each with one `RunFailed` and one end event, honours its limit, and appends nothing when
//! nothing is due (TMR-4, RUN-2, TMR-3); its entries and events read `embedder:engine`, and the
//! 0.5 release's `Client` decodes a journal and an event page that hold them (TMR-8). A drain
//! refuses a fire. Overdue runs drain in batches of the limit, by run ID on a shared deadline, and
//! a batch that is not full leaves none due (TMR-2). A claim may take an overdue run that has not
//! fired, and the next fire fences that execution; explain past a deadline agrees with a claim and
//! appends nothing (OPR-4); a timed-out run's fork, sent as explain offers it, gets a fresh
//! deadline (TMR-6, OPR-5).

#[path = "support/log.rs"]
mod ledger_log;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, Emitter, ErrorKind, RunId, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::{Engine, FireError, FireLimit, Fired};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, EmitBatchRequest, EmitRequest, ExplainRunRequest, ForkRunRequest,
    GetRunJournalRequest, GetRunRequest, HeartbeatRequest, JournalKind, ListEventsRequest,
    ListRunsRequest, Operations, PutFunctionRequest, RunStatus, StartRunRequest,
};
use tokio::net::TcpListener;

const T: i64 = 1_800_000_000_000;
const DEADLINE: i64 = T + 60_000;
const TIMED_OUT: &str = "ironflowx.run_timed_out";

struct Ready;

impl Readiness for Ready {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

fn engine_maker() -> Emitter {
    "embedder:engine".parse().unwrap()
}

struct Opened {
    _dir: tempfile::TempDir,
    clock: ManualClock,
    engine: Engine,
    admin: Call,
    key: String,
}

async fn open() -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let minted = opened.minted.unwrap();
    let key = minted.expose().to_owned();
    Opened {
        _dir: dir,
        clock,
        engine: opened.engine,
        admin: Call::with_key(minted),
        key,
    }
}

async fn start(o: &Opened) -> RunId {
    let start = StartRunRequest {
        function: "charge".into(),
        ..Default::default()
    };
    o.engine.start_run(&o.admin, start).await.unwrap().run_id
}

/// Puts "charge" on "v1" with a 60 s run timeout.
async fn put_timed(o: &Opened) {
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        step_timeout_seconds: None,
        ..Default::default()
    };
    o.engine.put_function(&o.admin, put).await.unwrap();
}

/// A claim of `run`, which must take it as execution 1, with a 300 s lease: its lease.
async fn claim(o: &Opened, run: RunId) -> String {
    // A claim waits for no fold; a read does, so the claim sees the run's start.
    let read = GetRunRequest {
        run_id: run.to_string(),
        ..GetRunRequest::default()
    };
    o.engine.get_run(&o.admin, read).await.unwrap();
    let claim = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(300),
        wait_seconds: Some(0),
    };
    let claim = o.engine.claim_run(&o.admin, claim).await.unwrap().unwrap();
    assert_eq!((claim.lease.run, claim.lease.execution), (run, 1));
    claim.lease.to_string()
}

/// A function with a 60 s run timeout and two runs of it, made at `T`: the first held by an
/// execution, whose lease it returns, the second queued.
async fn two_runs(o: &Opened) -> (RunId, String, RunId) {
    put_timed(o).await;
    let held = start(o).await;
    let lease = claim(o, held).await;
    let queued = start(o).await;
    (held, lease, queued)
}

async fn explain(o: &Opened, run: RunId) -> ironflowx_proto::Explanation {
    let req = ExplainRunRequest {
        run_id: run.to_string(),
    };
    o.engine.explain_run(&o.admin, req).await.unwrap()
}

async fn begin(o: &Opened, lease: &str, position: u32, name: &str) -> BeginStepResponse {
    let req = BeginStepRequest {
        lease: lease.to_owned(),
        position,
        name: name.into(),
        ..Default::default()
    };
    o.engine.begin_step(&o.admin, req).await.unwrap()
}

async fn fire(o: &Opened, limit: u16) -> Fired {
    o.engine
        .fire_due(FireLimit::new(limit).unwrap())
        .await
        .unwrap()
}

async fn end_events(o: &Opened) -> Vec<ironflowx_proto::Event> {
    let list = ListEventsRequest::default();
    let page = o.engine.list_events(&o.admin, list).await.unwrap();
    assert_eq!(page.next, None);
    page.events
}

/// TMR-4 and RUN-2 on `run`: failed by its run timeout, ended at `ended_at`, the fire's time, its
/// journal ending it once, by the engine, and one `ironflowx.run.failed` event naming it, emitted
/// by the engine.
async fn timed_out_once(o: &Opened, run: RunId, execution: u32, ended_at: i64) {
    let read = GetRunRequest {
        run_id: run.to_string(),
        ..GetRunRequest::default()
    };
    let read = o.engine.get_run(&o.admin, read).await.unwrap();
    let error = read.error.unwrap();
    assert_eq!(
        (
            read.status,
            error.code.as_deref(),
            error.step,
            read.ended_at
        ),
        (
            RunStatus::Failed,
            Some(TIMED_OUT),
            None,
            Some(Timestamp::from_millis(ended_at))
        ),
    );
    assert_eq!(
        error.message,
        format!("the run passed its deadline, {DEADLINE} ms after the epoch")
    );
    assert_eq!(read.deadline, Some(Timestamp::from_millis(DEADLINE)));
    let journal = GetRunJournalRequest {
        run_id: run.to_string(),
        ..Default::default()
    };
    let journal = o.engine.get_run_journal(&o.admin, journal).await.unwrap();
    let ends: Vec<_> = journal
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                JournalKind::Completed { .. } | JournalKind::Failed { .. }
            )
        })
        .collect();
    assert_eq!(ends.len(), 1, "one end of {run}");
    assert_eq!(ends[0].by, engine_maker());
    assert!(
        matches!(
            &ends[0].kind,
            JournalKind::Failed { execution: e, lost_leases: None, body_failures: 0, .. }
                if *e == execution
        ),
        "{:?}",
        ends[0].kind
    );
    let named = format!(r#""run_id":"{run}""#);
    let events: Vec<_> = end_events(o)
        .await
        .into_iter()
        .filter(|e| String::from_utf8_lossy(&e.data).contains(&named))
        .collect();
    assert_eq!(events.len(), 1, "one end event of {run}");
    assert_eq!(
        (events[0].name.as_str(), &events[0].emitted_by),
        ("ironflowx.run.failed", &engine_maker())
    );
}

#[tokio::test]
async fn a_run_timeout_ends_a_queued_run_and_a_held_one_once() {
    let o = open().await;
    let (held, lease, queued) = two_runs(&o).await;
    let deadline = Some(Timestamp::from_millis(DEADLINE));
    o.clock.set(Timestamp::from_millis(DEADLINE - 1));
    let before = end_events(&o).await.len();
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 0,
            next_due: deadline
        },
        "a millisecond before the deadline"
    );
    assert_eq!(
        end_events(&o).await.len(),
        before,
        "nothing due, nothing emitted"
    );
    // Due at the deadline itself; the limit leaves the later run ID for the next fire.
    o.clock.set(Timestamp::from_millis(DEADLINE));
    assert_eq!(
        fire(&o, 1).await,
        Fired {
            fired: 1,
            next_due: deadline
        }
    );
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 1,
            next_due: None
        }
    );
    o.clock.step(1_000);
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 0,
            next_due: None
        }
    );
    timed_out_once(&o, held, 1, DEADLINE).await;
    timed_out_once(&o, queued, 0, DEADLINE).await;
    // The execution that held it fares as for any ended run: its complete answers the end, and
    // appends nothing.
    let complete = CompleteRunRequest {
        lease,
        steps: 0,
        output: None,
    };
    let end = o.engine.complete_run(&o.admin, complete).await.unwrap();
    assert_eq!(
        (end.run_id, end.status, end.error.and_then(|e| e.code)),
        (held, RunStatus::Failed, Some(TIMED_OUT.to_owned()))
    );
    timed_out_once(&o, held, 1, DEADLINE).await;
    o.engine.close().await;
}

/// The run IDs of every `ironflowx.run.failed` event, oldest first: the order fires wrote them.
async fn failed_in_order(o: &Opened) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let list = ListEventsRequest {
            name: Some("ironflowx.run.failed".into()),
            cursor,
            ..Default::default()
        };
        let page = o.engine.list_events(&o.admin, list).await.unwrap();
        for event in &page.events {
            let data: serde_json::Value = serde_json::from_slice(&event.data).unwrap();
            ids.push(
                data["run_id"]
                    .as_str()
                    .expect("an end event names its run")
                    .to_owned(),
            );
        }
        cursor = page.next;
        if cursor.is_none() {
            ids.reverse();
            return ids;
        }
    }
}

/// TMR-2: 1,200 runs sharing one deadline, made by one emit of 100 events that 12 functions
/// trigger, drain in three fires of 500: 500, 500, then 200, each batch the next run IDs as text,
/// in that order. A run made a second later is not due, so after the batch that is not full
/// `next_due` is ahead, that run's deadline, and a fire at the same time finds nothing due.
#[tokio::test]
async fn twelve_hundred_overdue_runs_drain_in_three_fires_by_run_id() {
    let o = open().await;
    for i in 0..12 {
        let put = PutFunctionRequest {
            name: format!("f{i:02}"),
            code: "v1".into(),
            triggers: vec!["order.placed".into()],
            run_timeout_seconds: Some(60),
            ..Default::default()
        };
        o.engine.put_function(&o.admin, put).await.unwrap();
    }
    let item = EmitRequest {
        name: "order.placed".into(),
        data: None,
        content_type: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    let batch = EmitBatchRequest {
        items: vec![item; 100],
    };
    o.engine.emit_batch(&o.admin, batch).await.unwrap();
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let list = ListRunsRequest {
            cursor,
            ..Default::default()
        };
        let page = o.engine.list_runs(&o.admin, list).await.unwrap();
        ids.extend(page.runs.iter().map(|r| r.run_id.to_string()));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids.len(), 1_200, "the fixture: 100 events, 12 runs each");
    ids.sort_unstable();
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        ..Default::default()
    };
    o.engine.put_function(&o.admin, put).await.unwrap();
    o.clock.step(1_000);
    start(&o).await;
    let (deadline, ahead) = (DEADLINE, Some(Timestamp::from_millis(DEADLINE + 1_000)));
    o.clock.set(Timestamp::from_millis(deadline));
    let full = Fired {
        fired: 500,
        next_due: Some(Timestamp::from_millis(deadline)),
    };
    // The last is not full, so nothing due is left: the next deadline is the later run's, ahead.
    let last = Fired {
        fired: 200,
        next_due: ahead,
    };
    let answers = [
        fire(&o, 500).await,
        fire(&o, 500).await,
        fire(&o, 500).await,
    ];
    assert_eq!(answers, [full, full, last], "500, 500, then 200");
    let none = Fired {
        fired: 0,
        next_due: ahead,
    };
    assert_eq!(fire(&o, 500).await, none, "nothing due remains");
    // Fires commit one after another, so the three batches were the next IDs each time, in order.
    assert_eq!(failed_in_order(&o).await, ids, "every run, by run ID");
    o.engine.close().await;
}

#[tokio::test]
async fn a_fire_while_the_engine_drains_is_refused() {
    let o = open().await;
    let (_, _, _) = two_runs(&o).await;
    o.clock.set(Timestamp::from_millis(DEADLINE));
    o.engine.begin_drain();
    let refused = o.engine.fire_due(FireLimit::MAX).await;
    assert_eq!(refused, Err(FireError::Draining));
    assert_eq!(end_events(&o).await.len(), 0, "nothing fired");
    o.engine.close().await;
}

/// TMR-8: the 0.5 release's `Client` decodes a journal and an event page that hold fired entries,
/// and reads their maker as `embedder:engine`. It runs in a process of its own, `ci/client-05`,
/// since the 0.5 release pins another `serde_json` than this checkout's (D187).
#[tokio::test]
async fn a_05_client_reads_fired_entries() {
    let o = open().await;
    let (held, _, queued) = two_runs(&o).await;
    o.clock.set(Timestamp::from_millis(DEADLINE));
    assert_eq!(fire(&o, 500).await.fired, 2);
    let Opened {
        engine, key, _dir, ..
    } = o;
    let engine = Arc::new(engine);
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Ready);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router(slot.clone())).into_future());
    let runs = [held.to_string(), queued.to_string()];
    let (status, stderr) = tokio::task::spawn_blocking(move || client_05(&url, &key, &runs))
        .await
        .unwrap();
    assert!(status.success(), "{status}: {stderr}");
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    slot.close();
    Arc::try_unwrap(engine).ok().unwrap().close().await;
}

/// How long the drop of a [`Reaped`] waits for the child that it killed to end, and the test for
/// the client's stderr to close after that: a killed child ends at once, and the rest is the margin
/// for a loaded machine.
const REAP_BOUND: Duration = Duration::from_secs(10);

/// A child process killed and reaped however its caller leaves, a panic included. Its drop kills
/// the child if it is not reaped, and reaps it within [`REAP_BOUND`]. The drop does not panic: a
/// panic in a drop while a panic unwinds stops the whole test binary. It writes to stderr a kill
/// that fails, a wait that fails, and a child that does not end within the bound.
struct Reaped(Child);

impl Reaped {
    /// Waits up to `bound` for the child to end: its status, or `None` if it has not ended.
    fn wait_within(&mut self, bound: Duration) -> std::io::Result<Option<ExitStatus>> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(Some(status));
            }
            if started.elapsed() >= bound {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        // A reaped child gives its status again, and gets no signal.
        if let Ok(Some(_)) = self.0.try_wait() {
            return;
        }
        let id = self.0.id();
        if let Err(error) = self.0.kill() {
            let _ = writeln!(std::io::stderr(), "the kill of {id}: {error}");
        }
        match self.wait_within(REAP_BOUND) {
            Ok(Some(_)) => {}
            Ok(None) => {
                let _ = writeln!(std::io::stderr(), "{id} did not end within {REAP_BOUND:?}");
            }
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "the wait for {id}: {error}");
            }
        }
    }
}

/// Runs `ci/client-05` against `url` with the admin key on its stdin, never in its arguments
/// (TEN-3), and waits up to a minute for it: its exit status and what it wrote to stderr, read as
/// it runs so a long diagnostic cannot fill the pipe and stall it.
fn client_05(url: &str, key: &str, runs: &[String]) -> (ExitStatus, String) {
    let (client, built) = client_05_built();
    let mut child = Reaped(
        Command::new(client)
            .arg(url)
            .args(runs)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Started: another run may build over the executable now.
    drop(built);
    let mut pipe = child.0.stderr.take().unwrap();
    let (send, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = pipe.read_to_string(&mut text);
        let _ = send.send(text);
    });
    // A client that left first fails without the key, which its status shows; the end is closed
    // as the handle drops.
    let _ = writeln!(child.0.stdin.take().unwrap(), "{key}");
    let status = child.wait_within(Duration::from_secs(60)).unwrap();
    drop(child);
    // The client has ended, or its guard wrote to stderr why not: the pipe's last end closes as
    // the client ends, and the read ends then.
    let stderr = match read.recv_timeout(REAP_BOUND) {
        Ok(text) => text,
        Err(RecvTimeoutError::Timeout) => {
            panic!("ci/client-05's stderr did not close within {REAP_BOUND:?}")
        }
        Err(RecvTimeoutError::Disconnected) => panic!("the read of ci/client-05's stderr failed"),
    };
    let status = status.unwrap_or_else(|| panic!("ci/client-05 took over a minute: {stderr}"));
    (status, stderr)
}

/// `ci/client-05`'s executable: the one `IRONFLOWX_CLIENT_05` names, else one built now, every
/// run, so it is always the client of this checkout's sources and this run's settings. The 0.5
/// release's build script rewrites a file it reads, so Cargo builds it again every time, in
/// seconds: a caller that runs the test many times, as `ci/stable.sh` does, builds it once and
/// names it (`ci/README.md`). The build has a target directory of its own under the test target's
/// (`CARGO_TARGET_TMPDIR`), so it does not wait on the lock of the build running this test. Runs
/// of the test share that directory and so the executable's path: the file lock returned, held
/// from before the build until the client has started, keeps another run's build from replacing
/// it in between. An offline run fetches its dependencies first.
fn client_05_built() -> (PathBuf, Option<std::fs::File>) {
    if let Some(named) = std::env::var_os("IRONFLOWX_CLIENT_05") {
        return (PathBuf::from(named), None);
    }
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("client-05");
    std::fs::create_dir_all(&target).unwrap();
    let lock = std::fs::File::create(target.join("lock")).unwrap();
    lock.lock().unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ci/client-05/Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .env("CARGO_TARGET_DIR", &target)
        .args(["build", "--quiet", "--locked"])
        // Diagnostics rendered to stderr, which the test shows; artifacts as JSON on stdout.
        .arg("--message-format=json-render-diagnostics")
        .arg("--manifest-path")
        .arg(manifest)
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "ci/client-05 did not build: {}",
        built.status
    );
    let executable = String::from_utf8(built.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .expect("Cargo reports client-05's executable");
    (executable, Some(lock))
}

/// A claim may take a queued run whose deadline has passed and not fired: explain says so first,
/// as the claim does (OPR-4). The next fire fails the run and fences that execution: its begin and
/// its completion answer the end, and its heartbeat is refused, each appending nothing (TMR-3,
/// TMR-4).
#[tokio::test]
async fn a_claim_takes_an_overdue_run_and_the_next_fire_fences_that_execution() {
    let o = open().await;
    put_timed(&o).await;
    let run = start(&o).await;
    // Past the deadline, so a claim that refused an overdue run would fail here.
    o.clock.set(Timestamp::from_millis(DEADLINE + 1));
    let deadline = Some(Timestamp::from_millis(DEADLINE));
    let waiting = explain(&o, run).await;
    assert_eq!(
        (waiting.reason.as_str(), waiting.deadline),
        ("waiting_for_claim", deadline)
    );
    let lease = claim(&o, run).await;
    let held = explain(&o, run).await;
    assert_eq!((held.reason.as_str(), held.deadline), ("leased", deadline));
    assert_eq!(
        begin(&o, &lease, 1, "pay").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 1,
            next_due: None
        }
    );
    timed_out_once(&o, run, 1, DEADLINE + 1).await;
    let log = ledger_log::log(o._dir.path());
    let BeginStepResponse::Ended(end) = begin(&o, &lease, 1, "pay").await else {
        panic!("the begin of a timed-out run answers its end");
    };
    assert_eq!(
        (end.run_id, end.status, end.error.and_then(|e| e.code)),
        (run, RunStatus::Failed, Some(TIMED_OUT.to_owned()))
    );
    let complete = CompleteRunRequest {
        lease: lease.clone(),
        steps: 1,
        output: None,
    };
    let end = o.engine.complete_run(&o.admin, complete).await.unwrap();
    assert_eq!(
        (end.run_id, end.status, end.error.and_then(|e| e.code)),
        (run, RunStatus::Failed, Some(TIMED_OUT.to_owned()))
    );
    let beat = HeartbeatRequest {
        leases: vec![lease],
    };
    let beat = o.engine.heartbeat(&o.admin, beat).await.unwrap();
    let [Err(refused)] = beat.results.as_slice() else {
        panic!(
            "the heartbeat of a fenced execution refuses: {:?}",
            beat.results
        );
    };
    assert_eq!(
        (refused.kind, refused.hint.as_deref()),
        (ErrorKind::Conflict, Some("this execution is over"))
    );
    assert!(ledger_log::log(o._dir.path()) == log, "the calls appended");
    timed_out_once(&o, run, 1, DEADLINE + 1).await;
    o.engine.close().await;
}

/// Past a deadline and before the fire, explaining a queued run and a held one twice at one time
/// answers the same, with the deadline as a fact, the reason a claim would find, and appends
/// nothing (T11, OPR-4).
#[tokio::test]
async fn explaining_twice_past_a_deadline_before_the_fire_answers_the_same_and_appends_nothing() {
    let o = open().await;
    let (held, _, queued) = two_runs(&o).await;
    o.clock.set(Timestamp::from_millis(DEADLINE + 1_000));
    let log = ledger_log::log(o._dir.path());
    for (run, reason) in [(queued, "waiting_for_claim"), (held, "leased")] {
        let first = explain(&o, run).await;
        let second = explain(&o, run).await;
        assert_eq!(first, second, "{run}");
        assert_eq!(
            (first.reason.as_str(), first.deadline),
            (reason, Some(Timestamp::from_millis(DEADLINE)))
        );
    }
    assert!(ledger_log::log(o._dir.path()) == log, "explain appended");
    assert_eq!(fire(&o, 500).await.fired, 2, "both were still due");
    o.engine.close().await;
}

/// XPL-024's fork, its request sent as explain offers it and decoded as a door decodes one, is
/// accepted (OPR-5): from the step left open, with a fresh deadline from the function's run
/// timeout, on its `GetRun` and its journal's `forked` entry (TMR-6).
#[tokio::test]
async fn a_timed_out_runs_fork_sent_as_it_stands_gets_a_fresh_deadline() {
    let o = open().await;
    put_timed(&o).await;
    let run = start(&o).await;
    let lease = claim(&o, run).await;
    assert_eq!(
        begin(&o, &lease, 1, "reserve").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let complete = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    o.engine.complete_step(&o.admin, complete).await.unwrap();
    assert_eq!(
        begin(&o, &lease, 2, "pay").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    o.clock.set(Timestamp::from_millis(DEADLINE));
    assert_eq!(fire(&o, 500).await.fired, 1);
    let explained = explain(&o, run).await;
    let [next] = explained.next.as_slice() else {
        panic!("one next: {:?}", explained.next);
    };
    assert_eq!(next.operation, "ForkRun");
    let wire: ironflowx_proto::wire::ForkRunRequest = serde_json::from_str(&next.request).unwrap();
    let req = ForkRunRequest::try_from(wire).unwrap();
    assert_eq!(
        (req.run_id.as_str(), req.from_step),
        (run.to_string().as_str(), 2)
    );
    o.clock.step(30_000);
    let forked = o.clock.now();
    let fork = o.engine.fork_run(&o.admin, req).await.unwrap();
    assert!(!fork.duplicate);
    let deadline = Some(Timestamp::from_millis(forked.as_millis() + 60_000));
    let read = GetRunRequest {
        run_id: fork.run_id.to_string(),
        ..GetRunRequest::default()
    };
    let read = o.engine.get_run(&o.admin, read).await.unwrap();
    assert_eq!(
        (read.status, read.steps, read.created_at, read.deadline),
        (RunStatus::Queued, 1, forked, deadline)
    );
    let journal = GetRunJournalRequest {
        run_id: fork.run_id.to_string(),
        ..Default::default()
    };
    let journal = o.engine.get_run_journal(&o.admin, journal).await.unwrap();
    let first = journal.entries.first().map(|e| &e.kind);
    assert!(
        matches!(first, Some(JournalKind::ForkFrom { deadline: d, .. }) if *d == deadline),
        "{first:?}"
    );
    o.engine.close().await;
}
