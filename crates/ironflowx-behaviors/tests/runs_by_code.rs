//! `ListRuns` by code label (#326) at the Engine and Client seams: runs of one function on two
//! labels, listed by `code` alone, with `status`, and by a label no run has, newest first and
//! paged as 0.4's lists are; a `code` outside 0.4's label rules keeps 0.4's refusal.

use std::num::NonZeroU32;
use std::sync::Arc;

use ironflowx_cell::ManualClock;
use ironflowx_core::limits::MAX_FUNCTION_NAME_BYTES as MAX;
use ironflowx_core::{ErrorKind, RunId, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    Call, ClaimRunRequest, Client, GetRunRequest, ListRunsRequest, Operations, PutFunctionRequest,
    RunStatus, StartRunRequest,
};
use tokio::net::TcpListener;

struct Ready;

impl Readiness for Ready {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

async fn put(ops: &impl Operations, admin: &Call, code: &str) {
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: code.into(),
        ..Default::default()
    };
    ops.put_function(admin, put).await.unwrap();
}

async fn start(ops: &impl Operations, admin: &Call) -> RunId {
    let start = StartRunRequest {
        function: "charge".into(),
        ..Default::default()
    };
    ops.start_run(admin, start).await.unwrap().run_id
}

/// Every run the list names, page by page at `limit`, and how many pages it took.
async fn listed(
    ops: &impl Operations,
    admin: &Call,
    code: &str,
    status: Option<RunStatus>,
    limit: u32,
) -> (Vec<RunId>, usize) {
    let (mut runs, mut pages, mut cursor) = (Vec::new(), 0, None);
    loop {
        let req = ListRunsRequest {
            code: Some(code.to_owned()),
            status,
            limit: NonZeroU32::new(limit),
            cursor,
            ..Default::default()
        };
        let page = ops.list_runs(admin, req).await.unwrap();
        pages += 1;
        for run in &page.runs {
            assert_eq!(run.code, code, "a run of another label");
        }
        runs.extend(page.runs.iter().map(|r| r.run_id));
        cursor = page.next;
        if cursor.is_none() {
            return (runs, pages);
        }
    }
}

async fn by_code(ops: &impl Operations, admin: &Call, adapter: &str) {
    put(ops, admin, "v1").await;
    let mut v1 = Vec::new();
    for _ in 0..3 {
        v1.push(start(ops, admin).await);
    }
    put(ops, admin, "v2").await;
    let mut v2 = Vec::new();
    for _ in 0..2 {
        v2.push(start(ops, admin).await);
    }
    // The oldest v1 run is claimed, so `running`; the rest stay `queued`.
    let read = GetRunRequest {
        run_id: v1[0].to_string(),
    };
    ops.get_run(admin, read).await.unwrap();
    let claim = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        wait_seconds: Some(0),
        ..Default::default()
    };
    let claimed = ops
        .claim_run(admin, claim)
        .await
        .unwrap()
        .expect("a due run");
    assert_eq!(claimed.lease.run, v1[0], "{adapter}: the oldest is claimed");
    let newest_first = |runs: &[RunId]| runs.iter().rev().copied().collect::<Vec<_>>();
    let cases = [
        ("v1", None, 2, newest_first(&v1), 2),
        ("v2", None, 20, newest_first(&v2), 1),
        ("v1", Some(RunStatus::Queued), 1, newest_first(&v1[1..]), 2),
        ("v1", Some(RunStatus::Running), 20, vec![v1[0]], 1),
        ("v2", Some(RunStatus::Running), 20, vec![], 1),
        ("v3", None, 20, vec![], 1),
    ];
    for (code, status, limit, expected, pages) in cases {
        let got = listed(ops, admin, code, status, limit).await;
        assert_eq!(
            got,
            (expected, pages),
            "{adapter}: {code} {status:?} by {limit}"
        );
    }
    let message = format!("a code label is 1 to {MAX} bytes of letters, digits, '.', '_' and '-'");
    for code in ["", "v 1", "v@1", &"v".repeat(MAX + 1)] {
        let req = ListRunsRequest {
            code: Some(code.to_owned()),
            ..Default::default()
        };
        let err = ops.list_runs(admin, req).await.unwrap_err();
        let expected = (ErrorKind::Invalid, message.as_str(), None);
        let got = (err.kind, err.message.as_str(), err.reason.as_deref());
        assert_eq!(got, expected, "{adapter}: {code:?}");
    }
    let longest = ListRunsRequest {
        code: Some("v".repeat(MAX)),
        ..Default::default()
    };
    let page = ops.list_runs(admin, longest).await.unwrap();
    assert_eq!(
        (page.runs.len(), page.next),
        (0, None),
        "{adapter}: {MAX} bytes"
    );
}

#[tokio::test]
async fn runs_list_by_code_through_the_engine() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(directory.path(), clock, None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    by_code(&opened.engine, &admin, "engine").await;
    opened.engine.close().await;
}

#[tokio::test]
async fn runs_list_by_code_through_the_door() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(directory.path(), clock, None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    let engine = Arc::new(opened.engine);
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Ready);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(axum::serve(listener, router(slot.clone())).into_future());
    by_code(&client, &admin, "door").await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    slot.close();
    Arc::try_unwrap(engine).ok().unwrap().close().await;
}
