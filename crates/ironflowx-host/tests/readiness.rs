use std::sync::Arc;
use std::time::Duration;

use ironflowx_doors::{Readiness, WaitingOn};
use ironflowx_host::EngineReadiness;
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{EmitRequest, ListEnvironmentsRequest, Operations};
use rusqlite::Connection;

#[tokio::test]
async fn readiness_tracks_control_plane_recovery_and_ledger_fault() {
    let dir = tempfile::tempdir().unwrap();
    let opened = Engine::open(dir.path(), HostClock, None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let readiness = EngineReadiness::new(engine.clone());
    let call = engine.embedder_call("readiness-test").unwrap();

    let control = Connection::open(dir.path().join("control.db")).unwrap();
    let hide_environments = "ALTER TABLE environments RENAME TO environments_gone";
    control.execute_batch(hide_environments).unwrap();
    assert_eq!(readiness.ready().await, Err(WaitingOn::ControlPlane));

    control
        .execute_batch("ALTER TABLE environments_gone RENAME TO environments")
        .unwrap();
    assert_eq!(readiness.ready().await, Ok(()));

    let environments = engine
        .list_environments(&call, ListEnvironmentsRequest {})
        .await
        .unwrap();
    let read_db = dir
        .path()
        .join("ledgers")
        .join(environments[0].env.id().to_string())
        .join("read.db");
    Connection::open(read_db).unwrap().execute_batch(
        "CREATE TRIGGER fail_fold BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'fault'); END"
    ).unwrap();
    let faulted = engine.faulted();
    engine
        .emit(
            &call,
            EmitRequest {
                content_type: None,
                name: "order.placed".into(),
                data: None,
                metadata: None,
                version: None,
                idempotency_key: None,
            },
        )
        .await
        .expect("the log acknowledges before folding");
    tokio::time::timeout(Duration::from_secs(5), faulted)
        .await
        .expect("ledger fault");
    assert_eq!(readiness.ready().await, Err(WaitingOn::Ledger));

    control.execute_batch(hide_environments).unwrap();
    assert_eq!(
        readiness.ready().await,
        Err(WaitingOn::ControlPlane),
        "both parts failed"
    );
    drop(readiness);
    Arc::into_inner(engine).unwrap().close().await;
}
