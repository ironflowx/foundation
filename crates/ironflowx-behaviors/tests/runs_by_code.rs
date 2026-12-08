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
    Call, ClaimRunRequest, Client, GetRunRequest, ListRunsRequest, OpError, Operations,
    PutFunctionRequest, RunStatus, StartRunRequest,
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

/// Reads the list at `limit` once per page `expected` holds, following each `next`: each page's
/// runs are its expected runs, and every page but the last has a `next`, which the last lacks.
async fn pages(
    ops: &impl Operations,
    admin: &Call,
    (code, status, limit): (&str, Option<RunStatus>, u32),
    expected: &[Vec<RunId>],
    case: &str,
) {
    let mut cursor = None;
    for (index, runs) in expected.iter().enumerate() {
        let req = ListRunsRequest {
            code: Some(code.to_owned()),
            status,
            limit: NonZeroU32::new(limit),
            cursor,
            ..Default::default()
        };
        let page = ops.list_runs(admin, req).await.unwrap();
        let got: Vec<RunId> = page.runs.iter().map(|r| r.run_id).collect();
        let last = index + 1 == expected.len();
        assert_eq!(
            (&got, page.next.is_some()),
            (runs, !last),
            "{case}, page {index}"
        );
        cursor = page.next;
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
        ..GetRunRequest::default()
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
    let cases = [
        ("v1", None, 2, vec![vec![v1[2], v1[1]], vec![v1[0]]]),
        ("v2", None, 20, vec![vec![v2[1], v2[0]]]),
        (
            "v1",
            Some(RunStatus::Queued),
            1,
            vec![vec![v1[2]], vec![v1[1]]],
        ),
        ("v1", Some(RunStatus::Running), 20, vec![vec![v1[0]]]),
        ("v2", Some(RunStatus::Running), 20, vec![vec![]]),
        ("v3", None, 20, vec![vec![]]),
    ];
    for (code, status, limit, expected) in cases {
        let case = format!("{adapter}: {code} {status:?} by {limit}");
        pages(ops, admin, (code, status, limit), &expected, &case).await;
    }
    let message = format!("a code label is 1 to {MAX} bytes of letters, digits, '.', '_' and '-'");
    for code in ["", "v 1", "v@1", &"v".repeat(MAX + 1)] {
        let req = ListRunsRequest {
            code: Some(code.to_owned()),
            ..Default::default()
        };
        let err = ops.list_runs(admin, req).await.unwrap_err();
        let expected = OpError {
            kind: ErrorKind::Invalid,
            message: message.clone(),
            hint: None,
            reason: None,
        };
        assert_eq!(err, expected, "{adapter}: {code:?}");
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
