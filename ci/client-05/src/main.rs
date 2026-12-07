//! TMR-8 for `crates/ironflowx-behaviors/tests/run_timeouts.rs`: the 0.5 release's `Client`
//! decodes a journal and an event page that hold fired entries, and reads their maker as
//! `embedder:engine`. Run by that test against the engine it serves, in a process of its own
//! (D187).
//!
//! Usage: `client-05 <url> <run ID>...`, each run failed by a fired run timeout, with the admin
//! key as the first line of stdin, never an argument (TEN-3). It exits 0 when every check holds,
//! else 1, naming the first that failed.

use std::process::ExitCode;

use ironflowx_proto::{
    Call, Client, GetRunJournalRequest, JournalKind, ListEventsRequest, Operations,
};

const TIMED_OUT: &str = "ironflowx.run_timed_out";
const ENGINE: &str = "embedder:engine";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [url, runs @ ..] = &args[..] else {
        eprintln!("usage: client-05 <url> <run ID>..., the admin key on stdin");
        return ExitCode::from(2);
    };
    let mut key = String::new();
    if std::io::stdin().read_line(&mut key).is_err() || key.trim().is_empty() {
        eprintln!("client-05: no admin key on stdin");
        return ExitCode::from(2);
    }
    match check(url, key.trim(), runs).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(failed) => {
            eprintln!("client-05: {failed}");
            ExitCode::FAILURE
        }
    }
}

async fn check(url: &str, key: &str, runs: &[String]) -> Result<(), String> {
    let old = Client::new(url).map_err(|e| format!("client: {e:?}"))?;
    let admin = Call::with_key(ironflowx_core::Secret::new(key.to_owned()));
    for run in runs {
        let journal = GetRunJournalRequest {
            run_id: run.clone(),
            ..Default::default()
        };
        let journal = old
            .get_run_journal(&admin, journal)
            .await
            .map_err(|e| format!("journal of {run}: {e:?}"))?;
        let ends: Vec<_> = journal
            .entries
            .iter()
            .filter(|e| matches!(e.kind, JournalKind::Failed { .. }))
            .collect();
        let [end] = &ends[..] else {
            return Err(format!("0.5 reads {} ends of {run}", ends.len()));
        };
        if end.by.to_string() != ENGINE {
            return Err(format!("the end of {run} is by {}", end.by));
        }
        let JournalKind::Failed { error, .. } = &end.kind else {
            unreachable!()
        };
        if error.code.as_deref() != Some(TIMED_OUT) {
            return Err(format!("the end of {run} has code {:?}", error.code));
        }
    }
    let page = ListEventsRequest {
        name: Some("ironflowx.run.failed".into()),
        ..Default::default()
    };
    let page = old
        .list_events(&admin, page)
        .await
        .map_err(|e| format!("events: {e:?}"))?;
    if page.events.len() != runs.len() {
        return Err(format!(
            "{} end events, not {}",
            page.events.len(),
            runs.len()
        ));
    }
    if let Some(e) = page
        .events
        .iter()
        .find(|e| e.emitted_by.to_string() != ENGINE)
    {
        return Err(format!("an end event by {}: {e:?}", e.emitted_by));
    }
    Ok(())
}
