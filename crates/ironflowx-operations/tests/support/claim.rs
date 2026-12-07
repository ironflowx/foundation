use std::num::NonZeroU32;

use ironflowx_proto::{
    Call, Claim, ClaimRunRequest, GetRunRequest, ListEventsRequest, OpError, Operations,
};

/// A zero-wait claim reads the store as it stands. Read first to wait for every acknowledged fold.
/// The reader and executor must address the same ledger. The run ID selects a row to read.
pub async fn claim_after_fold(
    ops: &impl Operations,
    reader: &Call,
    run_id: Option<&str>,
    executor: &Call,
    req: ClaimRunRequest,
) -> Result<Option<Claim>, OpError> {
    if let Some(run_id) = run_id {
        let req = GetRunRequest {
            run_id: run_id.to_owned(),
            ..GetRunRequest::default()
        };
        ops.get_run(reader, req)
            .await
            .expect("read the run before claiming");
    } else {
        // An emit doesn't return its run IDs. An event read waits for the same fold.
        let req = ListEventsRequest {
            limit: NonZeroU32::new(1),
            cursor: None,
            name: None,
        };
        ops.list_events(reader, req)
            .await
            .expect("read the events before claiming");
    }
    ops.claim_run(executor, req).await
}
