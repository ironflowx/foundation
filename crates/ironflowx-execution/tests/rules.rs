//! Execution rules against an in-memory read store: `decide`, then `fold` of what it decided.
use ironflowx_execution::ExecutionTables as _;

use ironflowx_core::limits::{MAX_DATA_BYTES, MAX_FUNCTION_NAME_BYTES, MAX_IDEMPOTENCY_KEY_BYTES};
use ironflowx_core::{Emitter, ErrorKind, EventId, Lease, RunId, Scope, SequencedTime, Timestamp};
use ironflowx_execution::contract::{MemoryTables, summary};
use ironflowx_execution::{
    Begun, Command, Decision, Definition, Draws, ENGINE_RESERVE, Entry, Error, Event,
    ExecutionView, Explanation, ForkSource, Function, JournalBefore, JournalEntry, JournalKind,
    JournalPage, JournalRow, Next, Origin, Outcome, PageBudget, QueuedBecause, Reason, Refusal,
    Run, RunEnd, RunError, RunFilter, RunPage, RunSummary, Status, Step, StepRef, Stored,
    claim_pairs, decide, decode, encode, explain, fold, get_run, get_run_journal, list_runs,
    replay,
};

const T: i64 = 1_800_000_000_000;

#[derive(Default)]
struct Store {
    tables: MemoryTables,
    time: i64,
    /// The event time of the ledger's open, which delays a claim of a running run (RUN-18).
    opened: i64,
    drawn: usize,
    log: Vec<Entry>,
}

impl std::ops::Deref for Store {
    type Target = MemoryTables;

    fn deref(&self) -> &MemoryTables {
        &self.tables
    }
}

impl std::ops::DerefMut for Store {
    fn deref_mut(&mut self) -> &mut MemoryTables {
        &mut self.tables
    }
}

fn now(millis: i64) -> SequencedTime {
    // The ledger stamps event time; this stands in for it (D17).
    #[expect(clippy::disallowed_methods, reason = "a test stands in for the ledger")]
    SequencedTime::from_event_clock(Timestamp::from_millis(millis))
}

fn key(n: u8) -> Emitter {
    format!("key:0190b5f0-0000-7000-8000-00000000000{n}")
        .parse()
        .unwrap()
}

impl Store {
    /// Decides `cmd` as `by`, and folds what it decided: its outcome, entries and engine events.
    fn run_cmd(&mut self, cmd: Command, by: &Emitter) -> Result<Decision, Refusal> {
        let drawn = std::cell::Cell::new(self.drawn);
        let mut ids = std::iter::from_fn(|| {
            let i = drawn.replace(drawn.get() + 1);
            Some(
                format!("0190b5f0-0000-7000-8000-{:012}", i + 100)
                    .parse()
                    .unwrap(),
            )
        });
        let draws = Draws {
            run_ids: &mut ids,
            retry_jitter: &mut std::iter::repeat(32_768),
        };
        let decision = decide(
            &self.tables,
            &cmd,
            by,
            now(self.time),
            now(self.opened),
            draws,
        );
        self.drawn = drawn.get();
        let decision = decision.map_err(|e| match e {
            Error::Refused(r) => r,
            Error::Store(e) => panic!("the store failed: {e}"),
        })?;
        let (outcome, entries, events) = decision.clone().into_parts();
        let _ = (outcome, events);
        let stored: Vec<Stored> = entries.iter().cloned().map(Stored::from).collect();
        fold(
            &mut self.tables,
            &stored,
            Timestamp::from_millis(self.time),
            by,
        )
        .unwrap();
        self.log.extend(entries);
        Ok(decision)
    }

    fn outcome(&mut self, cmd: Command, by: &Emitter) -> Result<Outcome, Refusal> {
        self.run_cmd(cmd, by).map(|d| d.into_parts().0)
    }
}

fn definition() -> Definition {
    Definition {
        name: "charge".into(),
        code: "v1".into(),
        triggers: Vec::new(),
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    }
}

/// A store with "charge" put, a run of it started, and that run claimed by key 1: its lease.
fn claimed() -> (Store, Lease) {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    (s, claim.lease)
}

fn start() -> Command {
    start_with("charge", None, None)
}

fn start_with(function: &str, input: Option<&[u8]>, key: Option<&str>) -> Command {
    Command::StartRun {
        function: function.into(),
        input: input.map(<[u8]>::to_vec),
        idempotency_key: key.map(str::to_owned),
    }
}

fn claim(pairs: &[&str]) -> Command {
    Command::Claim {
        functions: pairs.iter().map(|p| (*p).to_owned()).collect(),
        lease_seconds: None,
        wait_seconds: None,
    }
}

fn begin(lease: &str, position: u32, name: &str) -> Command {
    Command::BeginStep {
        lease: lease.to_owned(),
        position,
        name: name.to_owned(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    }
}

fn complete_step(lease: &str, position: u32, output: &[u8]) -> Command {
    Command::CompleteStep {
        lease: lease.to_owned(),
        position,
        output: Some(output.to_vec()),
    }
}

fn complete(lease: &str, steps: u32) -> Command {
    Command::Complete {
        lease: lease.to_owned(),
        steps,
        output: None,
    }
}

fn kind_and_hint(r: &Refusal) -> (ErrorKind, Option<&str>) {
    (r.kind(), r.hint())
}

#[test]
fn a_run_is_put_started_claimed_stepped_and_completed() {
    let (mut s, lease) = claimed();
    let run = s.runs.values().next().unwrap().clone();
    assert_eq!((run.status, run.execution), (Status::Running, 1));
    assert_eq!(
        run.origin,
        Origin::Input(b"null".to_vec()),
        "a start without an input stores null"
    );
    assert_eq!(run.lease_until, Some(Timestamp::from_millis(T + 60_000)));
    assert_eq!(run.claimed_by, Some(key(1)));
    let lease = lease.to_string();
    let begun = s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    let output = br#"{"id":  9007199254740993}"#;
    let done = s
        .outcome(complete_step(&lease, 1, output), &key(1))
        .unwrap();
    assert_eq!(
        done,
        Outcome::StepCompleted {
            output: output.to_vec()
        }
    );
    let ended = s.run_cmd(complete(&lease, 1), &key(1)).unwrap();
    let (outcome, entries, events) = ended.into_parts();
    assert_eq!(
        outcome,
        Outcome::RunEnded(RunEnd {
            run: run.id,
            status: Status::Completed,
            error: None,
        })
    );
    assert!(matches!(entries.as_slice(), [Entry::RunCompleted(c)] if c.run() == run.id));
    assert_eq!(
        events.len(),
        1,
        "the run's end comes with its event (RUN-2)"
    );
    let run = s.runs.values().next().unwrap();
    assert_eq!(run.status, Status::Completed);
    assert_eq!(run.output.as_deref(), Some(b"null".as_slice()));
}

/// RUN-2: an ended run answers `ended` to a begin and a completion, appending nothing; a step's
/// completion gets the step's outcome, or `Conflict`.
#[test]
fn an_ended_run_appends_nothing() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "a"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    s.outcome(complete(&lease, 1), &key(1)).unwrap();
    let run = s.runs.values().next().unwrap().id;
    let end = RunEnd {
        run,
        status: Status::Completed,
        error: None,
    };
    for (cmd, answer) in [
        (complete(&lease, 1), Outcome::RunEnded(end.clone())),
        (complete(&lease, 5), Outcome::RunEnded(end.clone())),
        (
            begin(&lease, 2, "b"),
            Outcome::StepBegun(Begun::Ended(end.clone())),
        ),
    ] {
        let (outcome, entries, events) = s.run_cmd(cmd.clone(), &key(1)).unwrap().into_parts();
        assert!(entries.is_empty() && events.is_empty(), "{cmd:?}");
        assert_eq!(outcome, answer, "{cmd:?}");
    }
    let first = s.outcome(complete_step(&lease, 1, b"2"), &key(1)).unwrap();
    assert_eq!(
        first,
        Outcome::StepCompleted {
            output: b"1".to_vec()
        }
    );
    let over = s
        .outcome(complete_step(&lease, 2, b"2"), &key(1))
        .unwrap_err();
    assert_eq!(
        kind_and_hint(&over),
        (ErrorKind::Conflict, Some("this execution is over"))
    );
}

/// RUN-1: the fence's order: the lease and its run, then the execution, then the key. Each
/// refusal appends nothing.
#[test]
fn the_fence_answers_its_first_failure() {
    let (mut s, lease) = claimed();
    let unknown = Lease {
        run: "0190b5f0-0000-7000-8000-000000000999".parse().unwrap(),
        execution: 1,
    };
    let stale = Lease {
        execution: 2,
        ..lease
    };
    let superseded = (
        ErrorKind::Conflict,
        Some("this execution was superseded: stop working on this run"),
    );
    let foreign = (ErrorKind::Conflict, Some("another key holds this lease"));
    let cases = [
        (
            "not-a-lease".to_owned(),
            key(1),
            (ErrorKind::NotFound, None),
        ),
        (
            format!("{}.0", lease.run),
            key(1),
            (ErrorKind::NotFound, None),
        ),
        (unknown.to_string(), key(1), (ErrorKind::NotFound, None)),
        (stale.to_string(), key(1), superseded),
        (lease.to_string(), key(2), foreign),
        (stale.to_string(), key(2), superseded),
    ];
    for (lease, by, expected) in cases {
        for cmd in [
            begin(&lease, 1, "a"),
            complete_step(&lease, 1, b"1"),
            complete(&lease, 0),
        ] {
            let before = s.runs.clone();
            let refused = s.outcome(cmd.clone(), &by).unwrap_err();
            assert_eq!(kind_and_hint(&refused), expected, "{cmd:?} as {by}");
            assert_eq!(s.runs, before, "{cmd:?}");
            assert!(s.steps.is_empty());
        }
    }
    // A run never claimed is at execution 0, which no lease names.
    s.outcome(start(), &key(1)).unwrap();
    let queued = s.runs.values().find(|r| r.execution == 0).unwrap().id;
    let lease = Lease {
        run: queued,
        execution: 1,
    };
    let refused = s
        .outcome(complete(&lease.to_string(), 0), &key(1))
        .unwrap_err();
    assert_eq!(kind_and_hint(&refused), superseded);
}

/// What the request alone shows is answered before the fence.
#[test]
fn a_malformed_call_is_invalid_before_the_fence() {
    let (mut s, _) = claimed();
    for cmd in [
        begin("not-a-lease", 0, "a"),
        begin("not-a-lease", 1, ""),
        begin("not-a-lease", 1, "a\nb"),
        begin("not-a-lease", 1, &"x".repeat(257)),
        complete_step("not-a-lease", 0, b"1"),
        complete_step("not-a-lease", 1, b"{"),
        Command::Complete {
            lease: "not-a-lease".into(),
            steps: 0,
            output: Some(b"nope".to_vec()),
        },
    ] {
        let refused = s.outcome(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{cmd:?}");
    }
    let name = "é".repeat(128);
    let at_limit = s
        .outcome(begin("not-a-lease", 1, &name), &key(1))
        .unwrap_err();
    assert_eq!(at_limit.kind(), ErrorKind::NotFound, "256 bytes is a name");
}

/// The Steps table's rows that need no second execution, and the first outcome standing.
#[test]
fn a_step_answers_by_its_position() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let invalid = |s: &mut Store, cmd: Command| {
        let refused = s.outcome(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{cmd:?}");
    };
    invalid(&mut s, begin(&lease, 2, "a"));
    invalid(&mut s, complete_step(&lease, 1, b"1"));
    s.outcome(begin(&lease, 1, "a"), &key(1)).unwrap();
    // Open, begun by this execution: run again, appending nothing.
    let again = s
        .run_cmd(begin(&lease, 1, "a"), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!(
        again.0,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    assert!(again.1.is_empty());
    invalid(&mut s, begin(&lease, 2, "b"));
    invalid(&mut s, complete(&lease, 1));
    invalid(&mut s, complete(&lease, 2));
    invalid(&mut s, complete_step(&lease, 2, b"1"));
    let output = br#"{"id":  9007199254740993}"#;
    s.outcome(complete_step(&lease, 1, output), &key(1))
        .unwrap();
    // Recorded: that output, byte for byte, appending nothing; the first outcome stands.
    let recorded = output.to_vec();
    for (cmd, answer) in [
        (
            begin(&lease, 1, "a"),
            Outcome::StepBegun(Begun::Completed {
                output: recorded.clone(),
            }),
        ),
        (
            complete_step(&lease, 1, b"2"),
            Outcome::StepCompleted {
                output: recorded.clone(),
            },
        ),
    ] {
        let (outcome, entries, _) = s.run_cmd(cmd.clone(), &key(1)).unwrap().into_parts();
        assert!(entries.is_empty(), "{cmd:?}");
        assert_eq!(outcome, answer, "{cmd:?}");
    }
    invalid(&mut s, begin(&lease, 3, "c"));
    let next = s.outcome(begin(&lease, 2, "b"), &key(1)).unwrap();
    assert_eq!(
        next,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
}

/// LED-4 and LED-5: both inputs and both outputs use the event data JSON rules.
#[test]
fn every_execution_json_field_uses_the_event_data_rules() {
    let (mut s, lease) = claimed();
    let claimed_run = lease.run;
    let lease = lease.to_string();
    // The checks run before the fence, so every field can use the same live lease and payloads.
    for invalid_json in [
        b"not json".as_slice(),
        b"\"\xff\"",
        br#"{"inner":{"x":1,"\u0078":2}}"#,
        br#"{"inner":["\u0000"]}"#,
        br#"{"inner":["\uD800"]}"#,
        br#"{"\u0024redacted":true}"#,
    ] {
        for (field, cmd) in [
            ("run input", start_with("charge", Some(invalid_json), None)),
            (
                "step input",
                begin_with(&lease, 1, "pay", false, Some(invalid_json)),
            ),
            ("step output", complete_step(&lease, 1, invalid_json)),
            (
                "run output",
                Command::Complete {
                    lease: lease.clone(),
                    steps: 0,
                    output: Some(invalid_json.to_vec()),
                },
            ),
        ] {
            let Err(refused) = s.outcome(cmd, &key(1)) else {
                panic!("{field} JSON diagnostic: accepted invalid JSON");
            };
            assert_eq!(refused.kind(), ErrorKind::Invalid);
            let event_refusal = ironflowx_events::check_value(field, invalid_json, MAX_DATA_BYTES)
                .expect_err("the event data rules refuse this document");
            assert_eq!(
                refused.message(),
                event_refusal.message(),
                "{field} JSON diagnostic"
            );
            assert_eq!(refused.reason(), event_refusal.reason(), "{field} reason");
        }
    }
    // Escapes, paired surrogates and the marker below the top level are all legitimate.
    let valid = br#"{"inner":{"$redacted":"\uD83D\uDE00"}}"#;
    let answer = s
        .outcome(start_with("charge", Some(valid), None), &key(1))
        .unwrap();
    let (id, duplicate) = started(answer);
    assert!(!duplicate);
    assert_eq!(
        s.run(id).unwrap().unwrap().origin,
        Origin::Input(valid.to_vec())
    );
    let begun = s
        .outcome(begin_with(&lease, 1, "pay", false, Some(valid)), &key(1))
        .unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    let completed = s.outcome(complete_step(&lease, 1, valid), &key(1)).unwrap();
    assert_eq!(
        completed,
        Outcome::StepCompleted {
            output: valid.to_vec()
        }
    );
    let complete = Command::Complete {
        lease,
        steps: 1,
        output: Some(valid.to_vec()),
    };
    let ended = s.outcome(complete, &key(1)).unwrap();
    assert_eq!(
        ended,
        Outcome::RunEnded(RunEnd {
            run: claimed_run,
            status: Status::Completed,
            error: None,
        })
    );
    let run = s.run(claimed_run).unwrap().unwrap();
    assert_eq!(
        run.output.as_deref(),
        Some(valid.as_slice()),
        "run output bytes"
    );
}

/// Outputs meet the event data byte limit, with a diagnostic that names the field and its limit.
#[test]
fn an_output_follows_the_event_data_rules() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "a"), &key(1)).unwrap();
    let largest = format!("\"{}\"", "x".repeat(MAX_DATA_BYTES - 2)).into_bytes();
    let over = format!("\"{}\"", "x".repeat(MAX_DATA_BYTES - 1)).into_bytes();
    for (output, refused, reason) in [
        (
            over.as_slice(),
            "step output exceeds 524288 bytes",
            "value_too_large",
        ),
        (
            br#"{"a": 1, "a": 2}"#.as_slice(),
            "step output is invalid: ",
            "json_duplicate_key",
        ),
        (
            br#"{"$redacted": true}"#.as_slice(),
            "step output is invalid: ",
            "data_reserved_key",
        ),
        (
            b"not json".as_slice(),
            "step output is invalid: ",
            "invalid_json",
        ),
    ] {
        let r = s
            .outcome(complete_step(&lease, 1, output), &key(1))
            .unwrap_err();
        assert_eq!((r.kind(), r.reason()), (ErrorKind::Invalid, Some(reason)));
        assert!(r.message().starts_with(refused), "{}", r.message());
    }
    let done = s
        .outcome(complete_step(&lease, 1, &largest), &key(1))
        .unwrap();
    assert_eq!(
        done,
        Outcome::StepCompleted {
            output: largest.clone()
        }
    );
    let r = s
        .outcome(
            Command::Complete {
                lease: lease.clone(),
                steps: 1,
                output: Some(over),
            },
            &key(1),
        )
        .unwrap_err();
    assert_eq!(r.message(), "run output exceeds 524288 bytes");
    assert_eq!(r.reason(), Some("value_too_large"));
    let ended = s.outcome(
        Command::Complete {
            lease,
            steps: 1,
            output: Some(largest.clone()),
        },
        &key(1),
    );
    let run = s.runs.values().next().unwrap().id;
    let end = RunEnd {
        run,
        status: Status::Completed,
        error: None,
    };
    assert_eq!(ended, Ok(Outcome::RunEnded(end)));
    assert_eq!(s.runs.values().next().unwrap().output, Some(largest));
}

/// RUN-7: a claim takes only a run of a pair it named, the earliest due first; a run keeps its
/// label when the function is put again.
#[test]
fn a_claim_takes_only_a_pair_it_named() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let v2 = Definition {
        code: "v2".into(),
        ..definition()
    };
    s.outcome(Command::PutFunction(v2), &key(1)).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let take = |s: &mut Store, pairs: &[&str]| match s.outcome(claim(pairs), &key(1)).unwrap() {
        Outcome::Claimed(c) => c.map(|c| (c.code, c.lease.execution)),
        other => panic!("{other:?}"),
    };
    assert_eq!(take(&mut s, &["refund@v1", "charge@v3"]), None);
    assert_eq!(take(&mut s, &["charge@v2"]), Some(("v2".into(), 1)));
    assert_eq!(take(&mut s, &["charge@v2"]), None);
    assert_eq!(
        take(&mut s, &["charge@v1", "charge@v2"]),
        Some(("v1".into(), 1))
    );
    let codes: Vec<_> = s.runs.values().map(|r| r.code.as_str()).collect();
    assert_eq!(
        codes,
        ["v1", "v2"].map(str::to_owned).iter().collect::<Vec<_>>()
    );
}

/// A claim's request outside the rules is `Invalid`, and draws nothing.
#[test]
fn a_claim_outside_the_rules_is_refused() {
    let (mut s, _) = claimed();
    let many: Vec<String> = (0..101).map(|i| format!("f{i}@v1")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    for cmd in [
        claim(&[]),
        claim(&many),
        claim(&["charge"]),
        claim(&["charge@v1", "charge@v1"]),
        claim(&["a@b@c"]),
        Command::Claim {
            functions: vec!["charge@v1".into()],
            lease_seconds: Some(9),
            wait_seconds: None,
        },
        Command::Claim {
            functions: vec!["charge@v1".into()],
            lease_seconds: Some(901),
            wait_seconds: None,
        },
        Command::Claim {
            functions: vec!["charge@v1".into()],
            lease_seconds: None,
            wait_seconds: Some(21),
        },
    ] {
        let refused = s.outcome(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{cmd:?}");
        // A waiting claim checks it the same way before it reads.
        let refused = claim_pairs(&cmd).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{cmd:?}");
    }
    let hundred = &many[..100];
    assert_eq!(
        s.outcome(claim(hundred), &key(1)),
        Ok(Outcome::Claimed(None))
    );
    for (lease, wait) in [(10, 0), (900, 20)] {
        let cmd = Command::Claim {
            functions: vec!["x@v1".into()],
            lease_seconds: Some(lease),
            wait_seconds: Some(wait),
        };
        assert_eq!(claim_pairs(&cmd), Ok(vec![("x".into(), "v1".into())]));
        assert_eq!(s.outcome(cmd, &key(1)), Ok(Outcome::Claimed(None)));
    }
}

/// A waiting claim's pairs: in name order, as the claim's query takes them; a command that is no
/// claim is `Invalid`.
#[test]
fn a_waiting_claims_pairs_are_its_own() {
    let pairs = claim_pairs(&claim(&["refund@v2", "charge@v1"])).unwrap();
    let pair = |n: &str, c: &str| (n.to_owned(), c.to_owned());
    assert_eq!(pairs, [pair("charge", "v1"), pair("refund", "v2")]);
    assert_eq!(
        claim_pairs(&start()).unwrap_err().kind(),
        ErrorKind::Invalid
    );
}

/// A put follows the function rules this release checks, and an identical one appends nothing.
#[test]
fn a_put_checks_its_names_and_triggers() {
    let mut s = Store::default();
    let put = |s: &mut Store, d: Definition| s.run_cmd(Command::PutFunction(d), &key(1));
    for bad in [
        Definition {
            name: String::new(),
            ..definition()
        },
        Definition {
            name: "a@b".into(),
            ..definition()
        },
        Definition {
            name: "x".repeat(129),
            ..definition()
        },
        Definition {
            code: String::new(),
            ..definition()
        },
        Definition {
            triggers: (0..11).map(|i| format!("e.{i}")).collect(),
            ..definition()
        },
        Definition {
            triggers: vec!["a".into(), "a".into()],
            ..definition()
        },
    ] {
        let refused = put(&mut s, bad.clone()).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{bad:?}");
        assert_eq!(refused.reason(), None, "{bad:?}");
    }
    for (trigger, reason) in [
        ("", "name_required"),
        ("order..placed", "name_empty_segment"),
        ("order placed", "name_invalid_character"),
        ("ironflowx.run.completed", "name_reserved"),
        (
            &"x".repeat(ironflowx_core::limits::MAX_EVENT_NAME_BYTES + 1),
            "name_too_long",
        ),
    ] {
        let bad = Definition {
            triggers: vec![trigger.into()],
            ..definition()
        };
        let refused = put(&mut s, bad).unwrap_err();
        assert_eq!(
            (refused.kind(), refused.reason()),
            (ErrorKind::Invalid, Some(reason))
        );
    }
    let longest = Definition {
        name: "x".repeat(128),
        triggers: vec!["b".into(), "a".into()],
        ..definition()
    };
    let (outcome, entries, _) = put(&mut s, longest.clone()).unwrap().into_parts();
    let Outcome::FunctionPut { function, changed } = outcome else {
        panic!("a put");
    };
    assert!(changed);
    assert_eq!(function.definition.triggers, ["a", "b"], "in name order");
    assert_eq!(entries.len(), 1);
    let (outcome, entries, _) = put(&mut s, longest).unwrap().into_parts();
    assert!(matches!(
        outcome,
        Outcome::FunctionPut { changed: false, .. }
    ));
    assert!(entries.is_empty(), "an identical put appends nothing");
}

/// A start of an unknown function is `NotFound` and draws no run ID.
#[test]
fn an_unknown_function_cannot_be_started() {
    let mut s = Store::default();
    let refused = s.outcome(start(), &key(1)).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.message()),
        (ErrorKind::NotFound, "function not found")
    );
    assert_eq!(s.drawn, 0);
}

/// Each entry reads back as it was written, and bytes cut short read as none.
#[test]
fn entries_round_trip() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let mut entries = Vec::new();
    for cmd in [
        begin(&lease, 1, "réserve"),
        complete_step(&lease, 1, b"[1]"),
        complete(&lease, 1),
    ] {
        entries.extend(s.run_cmd(cmd, &key(1)).unwrap().into_parts().1);
    }
    let put = Entry::FunctionPut(Definition {
        triggers: vec!["a".into()],
        max_attempts: Some(3),
        ..definition()
    });
    entries.push(put);
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    for origin in [Origin::Input(b"{}".to_vec()), Origin::Event(event_id(9))] {
        entries.push(Entry::RunCreated {
            run,
            sequence: 2,
            function: "charge".into(),
            code: "v1".into(),
            origin,
        });
    }
    entries.push(Entry::StartKey {
        key: "k-é".into(),
        run,
    });
    // A release, a heartbeat's renewal, and a lapsed lease's loss, and the tenth's failure.
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    for cmd in [heartbeat(&[&lease]), release(&lease)] {
        entries.extend(s.run_cmd(cmd, &key(1)).unwrap().into_parts().1);
    }
    let (mut s, _) = lost(9);
    s.time += 60_000;
    entries.extend(
        s.run_cmd(claim(&["charge@v1"]), &key(2))
            .unwrap()
            .into_parts()
            .1,
    );
    // A once step's unknown outcome, then a step-order failure, which names its step.
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin_with(&lease, 1, "email", true, None), &key(1))
        .unwrap();
    let lease = again(&mut s, &lease);
    for cmd in [begin(&lease, 1, "email"), begin(&lease, 1, "pay")] {
        entries.extend(s.run_cmd(cmd, &key(1)).unwrap().into_parts().1);
    }
    let kinds: Vec<_> = entries
        .iter()
        .map(|e| {
            let mut bytes = Vec::new();
            encode(&e.clone().into(), &mut bytes);
            bytes[0]
        })
        .collect();
    assert!(kinds.ends_with(&[12, 7, 13]), "the new kinds: {kinds:?}");
    // Any `Stored` encodes: a step's failure that names no step reads back as it was.
    let (run, position) = (the_run(&s).id, 1);
    let error = RunError {
        code: Some("e".into()),
        message: String::new(),
        step: None,
    };
    entries.push(Entry::StepFailed {
        run,
        position,
        error: error.clone(),
    });
    // Its presence byte is 0 or 1: a 2 there, with a step after it, does not decode.
    let mut bytes = Vec::new();
    let failed = Entry::StepFailed {
        run,
        position,
        error: RunError {
            step: step_ref(1, "s"),
            ..error
        },
    };
    encode(&failed.into(), &mut bytes);
    // The step's position (4 bytes) and name (4 bytes and "s") follow the presence byte.
    let presence = bytes.len() - 9 - 1;
    assert_eq!(bytes[presence], 1);
    bytes[presence] = 2;
    assert_eq!(decode(&mut bytes.as_slice()), None, "a presence byte of 2");
    for entry in entries {
        let mut bytes = Vec::new();
        encode(&entry.clone().into(), &mut bytes);
        let mut rest = bytes.as_slice();
        assert_eq!(decode(&mut rest).expect("an entry"), entry);
        assert!(rest.is_empty());
        for cut in 0..bytes.len() {
            assert_eq!(decode(&mut &bytes[..cut]), None, "{entry:?} cut at {cut}");
        }
    }
    assert_eq!(decode(&mut [0u8].as_slice()), None, "kind 0 is an event's");
}

/// Length-prefixed, as the codec writes a field.
fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Every kind a log may already hold (1 to 11, as 0.4's earlier slices wrote them) decodes from
/// its bytes, laid out here by hand, and to the entry it was.
#[test]
fn every_kind_on_main_decodes_from_its_bytes() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let mut entries = Vec::new();
    for cmd in [
        begin_with(&lease, 1, "r", true, Some(b"[]")),
        complete_step(&lease, 1, b"7"),
        complete(&lease, 1),
    ] {
        entries.extend(s.run_cmd(cmd, &key(1)).unwrap().into_parts().1);
    }
    let (mut s, lease) = claimed();
    for cmd in [
        heartbeat(&[&lease.to_string()]),
        release(&lease.to_string()),
        claim(&["charge@v1"]),
    ] {
        entries.extend(s.run_cmd(cmd, &key(1)).unwrap().into_parts().1);
    }
    let (mut s, _) = lost(9);
    s.time += 60_000;
    let claimed_again = s.run_cmd(claim(&["charge@v1"]), &key(2)).unwrap();
    entries.extend(claimed_again.into_parts().1);
    let run = the_run(&claimed().0).id.to_string();
    let run = run.as_bytes();
    let u32s = |n: u32| n.to_le_bytes();
    let mut wanted: Vec<Vec<u8>> = Vec::new();
    // 1: a function put, its triggers counted, each policy field present or not.
    let mut b = vec![1];
    field(&mut b, b"charge");
    field(&mut b, b"v1");
    b.extend_from_slice(&u32s(1));
    field(&mut b, b"a");
    b.extend_from_slice(&[1, 3, 0, 0, 0, 0, 0]);
    wanted.push(b);
    let put = Entry::FunctionPut(Definition {
        triggers: vec!["a".into()],
        max_attempts: Some(3),
        ..definition()
    });
    // 2: a run created, with its sequence as eight bytes.
    let mut b = vec![2];
    field(&mut b, run);
    b.extend_from_slice(&1u64.to_le_bytes());
    field(&mut b, b"charge");
    field(&mut b, b"v1");
    field(&mut b, b"null");
    wanted.push(b);
    let created = Entry::RunCreated {
        run: run_id(run),
        sequence: 1,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Input(b"null".to_vec()),
    };
    let mut decoded = Vec::new();
    for bytes in &wanted {
        let mut rest = bytes.as_slice();
        decoded.push(decode(&mut rest).expect("an entry"));
        assert!(rest.is_empty());
    }
    for (entry, bytes) in [put.clone(), created.clone()].iter().zip(&wanted) {
        let mut written = Vec::new();
        encode(&entry.clone().into(), &mut written);
        assert_eq!(&written, bytes, "kind {} is written as before", bytes[0]);
    }
    assert_eq!(decoded, [put, created]);
    // 11: a run an event created, as #221 wrote it: kind 2's fields, the event's ID for the input.
    let event = "0190b5f0-0000-7000-8000-000000000009";
    let mut b = vec![11];
    field(&mut b, run);
    b.extend_from_slice(&1u64.to_le_bytes());
    field(&mut b, b"charge");
    field(&mut b, b"v1");
    field(&mut b, event.as_bytes());
    let triggered = Entry::RunCreated {
        run: run_id(run),
        sequence: 1,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Event(event.parse().unwrap()),
    };
    let mut written = Vec::new();
    encode(&triggered.clone().into(), &mut written);
    assert_eq!(written, b, "kind 11 is written as before");
    assert_eq!(decode(&mut b.as_slice()), Some(triggered.into()));
    let mut seen = Vec::new();
    // 3 to 10: each as its slice wrote it, beside the entry `decide` makes now.
    for entry in entries {
        let mut bytes = Vec::new();
        encode(&entry.clone().into(), &mut bytes);
        let mut b = vec![kind_on_main(&entry)];
        field(&mut b, run_text(&entry).as_bytes());
        match &entry {
            Entry::Claimed {
                execution,
                lease_until,
                ..
            } => {
                b.extend_from_slice(&u32s(*execution));
                b.extend_from_slice(&lease_until.as_millis().to_le_bytes());
            }
            Entry::StepBegan {
                position,
                name,
                once,
                input,
                execution,
                ..
            } => {
                b.extend_from_slice(&u32s(*position));
                field(&mut b, name.as_bytes());
                b.push(u8::from(*once));
                match input {
                    None => b.push(0),
                    Some(input) => {
                        b.push(1);
                        field(&mut b, input);
                    }
                }
                b.extend_from_slice(&u32s(*execution));
            }
            Entry::StepCompleted {
                position, output, ..
            } => {
                b.extend_from_slice(&u32s(*position));
                field(&mut b, output);
            }
            Entry::RunCompleted(c) => field(&mut b, c.output()),
            Entry::LeaseRenewed { lease_until, .. } => {
                b.extend_from_slice(&lease_until.as_millis().to_le_bytes());
            }
            Entry::LeaseLost { lost_leases, .. } => b.extend_from_slice(&u32s(*lost_leases)),
            Entry::Released { .. } => {}
            Entry::RunFailed(f) => {
                field(&mut b, f.error().code.as_deref().unwrap().as_bytes());
                field(&mut b, f.error().message.as_bytes());
            }
            other => panic!("not a kind of 3 to 10: {other:?}"),
        }
        let kind = b[0];
        seen.push(kind);
        assert_eq!(bytes, b, "kind {kind} is written as before");
        let mut rest = b.as_slice();
        assert_eq!(decode(&mut rest).expect("an entry"), entry, "kind {kind}");
        assert!(rest.is_empty());
    }
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen, (3..=10).collect::<Vec<u8>>(), "every kind of 3 to 10");
}

/// Each kind as 0.4's first slices numbered it, apart from the encoder under test.
fn kind_on_main(entry: &Entry) -> u8 {
    match entry {
        Entry::Claimed { .. } => 3,
        Entry::StepBegan { .. } => 4,
        Entry::StepCompleted { .. } => 5,
        Entry::RunCompleted(_) => 6,
        Entry::LeaseRenewed { .. } => 7,
        Entry::LeaseLost { .. } => 8,
        Entry::Released { .. } => 9,
        Entry::RunFailed(_) => 10,
        other => panic!("not a kind of 3 to 10: {other:?}"),
    }
}

fn run_id(text: &[u8]) -> RunId {
    std::str::from_utf8(text).unwrap().parse().unwrap()
}

fn run_text(entry: &Entry) -> String {
    match entry {
        Entry::Claimed { run, .. }
        | Entry::StepBegan { run, .. }
        | Entry::StepCompleted { run, .. }
        | Entry::LeaseRenewed { run, .. }
        | Entry::LeaseLost { run, .. }
        | Entry::Released { run } => run.to_string(),
        Entry::RunCompleted(c) => c.run().to_string(),
        Entry::RunFailed(f) => f.run().to_string(),
        other => panic!("no run here: {other:?}"),
    }
}

/// A run created with an input is kind 2, byte for byte as before events created runs, so a
/// format-3 log written then reads the same; a run an event created is kind 11, whose event ID must
/// parse.
#[test]
fn a_run_created_reads_as_before_and_a_triggered_one_is_kind_11() {
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    // Kind 2 as #219 wrote it: run ID, sequence, function, code, then the input.
    let mut old = vec![2];
    for field in [run.to_string().as_bytes(), b"charge", b"v1", b"null"] {
        if field == b"charge" {
            old.extend_from_slice(&2u64.to_le_bytes());
        }
        old.extend_from_slice(&u32::try_from(field.len()).unwrap().to_le_bytes());
        old.extend_from_slice(field);
    }
    let started = Entry::RunCreated {
        run,
        sequence: 2,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Input(b"null".to_vec()),
    };
    assert_eq!(
        decode(&mut old.as_slice()).expect("kind 2"),
        started.clone()
    );
    let mut written = Vec::new();
    encode(&started.into(), &mut written);
    assert_eq!(written, old, "kind 2 is written as before");
    let triggered = Entry::RunCreated {
        run,
        sequence: 2,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Event(event_id(9)),
    };
    let mut bytes = Vec::new();
    encode(&triggered.into(), &mut bytes);
    assert_eq!(bytes[0], 11);
    let mut unparsed = bytes;
    let last = unparsed.len() - 1;
    unparsed[last] = b'x';
    assert_eq!(
        decode(&mut unparsed.as_slice()),
        None,
        "an event ID that does not parse"
    );
}

/// A claim as a log written before leases holds it (kind 3: the run, the execution, the deadline)
/// reads back, and its fold gives the run the lease length its deadline was decided with.
#[test]
fn a_claim_written_before_leases_reads_back_with_its_length() {
    let (s, _) = claimed();
    let run = the_run(&s);
    let mut bytes = vec![3];
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(run.id.to_string().as_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&(T + 15_000).to_le_bytes());
    let mut rest = bytes.as_slice();
    let entry = decode(&mut rest).expect("a claim");
    assert!(rest.is_empty());
    let mut s = s;
    fold(&mut s.tables, &[entry], Timestamp::from_millis(T), &key(2)).unwrap();
    let run = the_run(&s);
    assert_eq!((run.execution, run.lease_seconds), (2, 15));
}

/// A claim whose deadline is at or before its record's time folds to the shortest lease however
/// far before it is, and keeps its deadline (D127). `decide` writes one at it only at the last
/// timestamp, and none before it.
#[test]
fn a_claim_with_its_deadline_before_its_record_folds_to_10_seconds() {
    for (time, lease_until) in [
        (T, T),
        (T, T - 1),
        (T, T - 1_998),
        (T, T - 1_999),
        (T, T - 10_000),
        (i64::MAX, i64::MIN),
    ] {
        let (mut s, _) = claimed();
        let entry = Entry::Claimed {
            run: the_run(&s).id,
            execution: 2,
            lease_until: Timestamp::from_millis(lease_until),
        };
        fold(
            &mut s.tables,
            &[entry.into()],
            Timestamp::from_millis(time),
            &key(2),
        )
        .unwrap();
        let run = the_run(&s);
        let got = (run.execution, run.lease_until, run.lease_seconds);
        let want = (2, Some(Timestamp::from_millis(lease_until)), 10);
        assert_eq!(got, want, "deadline {lease_until} at {time}");
    }
}

/// A claim whose deadline saturates at the last timestamp keeps a lease of at least 10 seconds,
/// so a heartbeat keeps that deadline and another claim takes nothing.
#[test]
fn a_saturated_deadline_is_not_shortened_by_a_heartbeat() {
    // 500 ms left, below the shortest lease; and 10.5 s left, below an 11 s lease.
    for (left, seconds) in [(500, 10), (10_500, 11)] {
        let mut s = Store {
            time: i64::MAX - left,
            ..Store::default()
        };
        s.outcome(Command::PutFunction(definition()), &key(1))
            .unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let cmd = Command::Claim {
            functions: vec!["charge@v1".into()],
            lease_seconds: Some(seconds),
            wait_seconds: None,
        };
        let Outcome::Claimed(Some(claim)) = s.outcome(cmd, &key(1)).unwrap() else {
            panic!("a claim");
        };
        let last = Timestamp::from_millis(i64::MAX);
        assert_eq!(the_run(&s).lease_until, Some(last), "{left}");
        let lease = claim.lease.to_string();
        let renewed = s.outcome(heartbeat(&[&lease]), &key(1)).unwrap();
        assert_eq!(renewed, Outcome::Renewed(vec![Ok(last)]), "{left}");
        assert_eq!(claim_10(&mut s, &key(2)), None, "{left}");
    }
}

/// A run whose code handled a step's failure completes with that failure as its last error:
/// `ended` says so as `GetRun` does, and the same again when the call is repeated.
#[test]
fn a_completed_run_answers_its_last_error_as_it_reads() {
    let (mut s, first) = claimed();
    let first = first.to_string();
    s.outcome(begin_with(&first, 1, "email", true, None), &key(1))
        .unwrap();
    let lease = again(&mut s, &first);
    let Outcome::StepBegun(Begun::Failed { error }) =
        s.outcome(begin(&lease, 1, "email"), &key(1)).unwrap()
    else {
        panic!("an unknown outcome");
    };
    let end = RunEnd {
        run: the_run(&s).id,
        status: Status::Completed,
        error: Some(error),
    };
    let first_answer = s.outcome(complete(&lease, 1), &key(1)).unwrap();
    assert_eq!(first_answer, Outcome::RunEnded(end.clone()));
    assert_eq!(the_run(&s).error, end.error);
    let (again, entries, _) = s
        .run_cmd(complete(&lease, 1), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!((again, entries), (Outcome::RunEnded(end), Vec::new()));
}

/// A begin with every field.
fn begin_with(lease: &str, position: u32, name: &str, once: bool, input: Option<&[u8]>) -> Command {
    Command::BeginStep {
        lease: lease.to_owned(),
        position,
        name: name.to_owned(),
        once,
        input: input.map(<[u8]>::to_vec),
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    }
}

/// Key 1 releases the run of `lease` and claims it again: the next execution's lease.
fn again(s: &mut Store, lease: &str) -> String {
    s.outcome(release(lease), &key(1)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a released run is due");
    };
    claim.lease.to_string()
}

fn step_ref(position: u32, name: &str) -> Option<StepRef> {
    Some(StepRef {
        position,
        name: name.into(),
    })
}

/// A call that ended the run with the engine's `error`: one record of its failure and its event
/// (RUN-2), and the run failed with it, at the record's time.
fn fails_run(s: &mut Store, cmd: Command, error: &RunError) -> Outcome {
    let (outcome, entries, events) = s.run_cmd(cmd.clone(), &key(1)).unwrap().into_parts();
    let [Entry::RunFailed(failed)] = entries.as_slice() else {
        panic!("one failure: {entries:?}");
    };
    assert_eq!(failed.error(), error, "{cmd:?}");
    let [event] = events.as_slice() else {
        panic!("the failure comes with its event (RUN-2): {events:?}");
    };
    let run = the_run(s);
    let (name, data) = engine_event_parts(event);
    // Quotes are the only character these messages hold that JSON escapes.
    let json = |s: &str| format!("\"{}\"", s.replace('"', "\\\""));
    let expected = format!(
        r#"{{"run_id":"{}","function":"charge","code":"v1","error":{{"code":{},"message":{}}}}}"#,
        run.id,
        json(error.code.as_deref().unwrap()),
        json(&error.message)
    );
    assert_eq!((name.as_str(), data), ("ironflowx.run.failed", expected));
    assert_eq!(
        (run.status, run.error.as_ref(), run.lease_until),
        (Status::Failed, Some(error), None)
    );
    assert_eq!(run.ended_at, Some(Timestamp::from_millis(s.time)));
    outcome
}

/// An engine event's name and data, read from what it prints: its fields are private (RUN-14).
fn engine_event_parts(event: &ironflowx_execution::EngineEmit) -> (String, String) {
    let shown = format!("{event:?}");
    let name = shown.split('"').nth(1).expect("a name").to_owned();
    let bytes = shown
        .split('[')
        .nth(1)
        .expect("data")
        .split(']')
        .next()
        .unwrap();
    let data: Vec<u8> = bytes.split(", ").map(|b| b.parse().unwrap()).collect();
    (name, String::from_utf8(data).unwrap())
}

fn failed_end(s: &Store, error: &RunError) -> RunEnd {
    RunEnd {
        run: the_run(s).id,
        status: Status::Failed,
        error: Some(error.clone()),
    }
}

/// RUN-4, D110: a begin that names another step than the one recorded at its position fails the
/// run with `ironflowx.step_order`, naming the position and both names, whether that step is
/// recorded or open; the name is compared before the outcome is read.
#[test]
fn a_changed_step_order_fails_the_run_naming_both_steps() {
    for open in [false, true] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
        if !open {
            s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
        }
        let error = RunError {
            code: Some("ironflowx.step_order".into()),
            message: r#"step 1 is "reserve", not "pay""#.into(),
            step: step_ref(1, "reserve"),
        };
        let ended = fails_run(&mut s, begin(&lease, 1, "pay"), &error);
        let end = failed_end(&s, &error);
        assert_eq!(
            ended,
            Outcome::StepBegun(Begun::Ended(end.clone())),
            "{open}"
        );
        // Ended once (RUN-2): the same call again answers it, appending nothing.
        let (again, entries, events) = s
            .run_cmd(begin(&lease, 1, "pay"), &key(1))
            .unwrap()
            .into_parts();
        assert_eq!(
            (again, entries, events),
            (
                Outcome::StepBegun(Begun::Ended(end)),
                Vec::new(),
                Vec::new()
            )
        );
    }
}

/// D110: `CompleteRun` checks its `steps` count before the open step. More steps than begun is
/// `Invalid`, even with a step open; fewer fails the run with `ironflowx.step_order`, naming the
/// first step the code did not ask for, recorded or open (EXE-015, EXE-045); as many, with the last
/// open, is `Invalid`.
#[test]
fn complete_run_checks_its_steps_before_the_open_step() {
    for open in [false, true] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
        s.outcome(begin(&lease, 2, "pay"), &key(1)).unwrap();
        if !open {
            s.outcome(complete_step(&lease, 2, b"2"), &key(1)).unwrap();
        }
        let lease = again(&mut s, &lease);
        let before = s.runs.clone();
        let refused = s.outcome(complete(&lease, 3), &key(1)).unwrap_err();
        let fewer = "the run has begun 2 steps, fewer than 3";
        assert_eq!(
            (refused.kind(), refused.message()),
            (ErrorKind::Invalid, fewer),
            "{open}"
        );
        if open {
            let refused = s.outcome(complete(&lease, 2), &key(1)).unwrap_err();
            assert_eq!(refused.message(), "step 2 is open");
        }
        assert_eq!(s.runs, before, "{open}");
        let error = RunError {
            code: Some("ironflowx.step_order".into()),
            message: r#"the code completed after 1 steps, but step 2 "pay" was begun"#.into(),
            step: step_ref(2, "pay"),
        };
        let ended = fails_run(&mut s, complete(&lease, 1), &error);
        assert_eq!(ended, Outcome::RunEnded(failed_end(&s, &error)), "{open}");
    }
}

/// `CompleteRun` short of the steps begun names the first step it did not ask for: of three
/// begun, after one, step 2.
#[test]
fn complete_run_names_the_first_step_it_skipped() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    for (p, name) in [(1, "a"), (2, "b"), (3, "c")] {
        s.outcome(begin(&lease, p, name), &key(1)).unwrap();
        s.outcome(complete_step(&lease, p, b"1"), &key(1)).unwrap();
    }
    let error = RunError {
        code: Some("ironflowx.step_order".into()),
        message: r#"the code completed after 1 steps, but step 2 "b" was begun"#.into(),
        step: step_ref(2, "b"),
    };
    let ended = fails_run(&mut s, complete(&lease, 1), &error);
    assert_eq!(ended, Outcome::RunEnded(failed_end(&s, &error)));
}

/// Step 1,001 fails the run with `ironflowx.too_many_steps`, which names no step; until then a
/// `CompleteRun` past the steps begun is `Invalid` and appends nothing.
#[test]
fn a_run_has_at_most_1000_steps() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    for p in 1..=1_000 {
        s.outcome(begin(&lease, p, "s"), &key(1)).unwrap();
        if p == 1_000 {
            // One step at a time is checked before the most steps.
            let refused = s.outcome(begin(&lease, 1_001, "s"), &key(1)).unwrap_err();
            let open = "one step at a time: step 1000 is open";
            assert_eq!(
                (refused.kind(), refused.message()),
                (ErrorKind::Invalid, open)
            );
        }
        s.outcome(complete_step(&lease, p, b"1"), &key(1)).unwrap();
    }
    let before = s.runs.clone();
    let refused = s.outcome(complete(&lease, 1_001), &key(1)).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Invalid);
    assert_eq!(s.runs, before);
    let error = RunError {
        code: Some("ironflowx.too_many_steps".into()),
        message: "a run has at most 1000 steps".into(),
        step: None,
    };
    let ended = fails_run(&mut s, begin(&lease, 1_001, "one-more"), &error);
    assert_eq!(
        ended,
        Outcome::StepBegun(Begun::Ended(failed_end(&s, &error)))
    );
    assert_eq!(s.steps.len(), 1_000);
}

/// A step an earlier execution began and left open runs again: the begin is recorded for this
/// execution, which renews its lease and may then complete it. Its name, `once` and input stay
/// those of its first begin, whatever the later begin sends.
#[test]
fn a_step_left_open_by_an_earlier_execution_runs_again_as_first_begun() {
    let (mut s, first) = claimed();
    let first = first.to_string();
    s.outcome(
        begin_with(&first, 1, "reserve", false, Some(b"[1]")),
        &key(1),
    )
    .unwrap();
    let lease = again(&mut s, &first);
    s.time += 1_000;
    let (outcome, entries, _) = s
        .run_cmd(
            begin_with(&lease, 1, "reserve", true, Some(b"[2]")),
            &key(1),
        )
        .unwrap()
        .into_parts();
    assert_eq!(
        outcome,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    let run = the_run(&s);
    let renewed = Timestamp::from_millis(s.time + 60_000);
    assert_eq!(
        entries,
        vec![
            Entry::StepBegan {
                run: run.id,
                position: 1,
                name: "reserve".into(),
                once: false,
                input: Some(b"[1]".to_vec()),
                execution: 2,
            },
            Entry::LeaseRenewed {
                run: run.id,
                lease_until: renewed,
            },
        ]
    );
    let step = s.step(run.id, 1).unwrap();
    assert_eq!(
        (step.once, step.input.as_deref(), step.execution),
        (false, Some(&b"[1]"[..]), 2)
    );
    assert_eq!((run.steps, run.step.as_deref()), (1, Some("reserve")));
    // Now open in this execution: again it runs, appending nothing.
    let (outcome, entries, _) = s
        .run_cmd(begin(&lease, 1, "reserve"), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!(
        (outcome, entries),
        (
            Outcome::StepBegun(Begun::Run {
                attempt: 1,
                timeout_at: None
            }),
            Vec::new()
        )
    );
    let completed = s.outcome(complete_step(&lease, 1, b"9"), &key(1)).unwrap();
    assert_eq!(
        completed,
        Outcome::StepCompleted {
            output: b"9".to_vec()
        }
    );
}

/// RUN-5, D93: a `once` step an earlier execution began and left open is not begun again: it is
/// failed with `ironflowx.unknown_outcome`, its recorded outcome and the run's last error, and the
/// execution goes on. Its `once` is its first begin's. Every later answer for it is that failure,
/// appending nothing; a completion of it too, as the first outcome stands (RUN-3).
#[test]
fn a_once_step_left_open_fails_with_an_unknown_outcome() {
    let (mut s, first) = claimed();
    let first = first.to_string();
    s.outcome(begin_with(&first, 1, "email", true, None), &key(1))
        .unwrap();
    // Sent again by the execution that began it, it runs, appending nothing (D109).
    let (again_by_it, entries, events) = s
        .run_cmd(begin_with(&first, 1, "email", true, None), &key(1))
        .unwrap()
        .into_parts();
    let runs = Outcome::StepBegun(Begun::Run {
        attempt: 1,
        timeout_at: None,
    });
    assert_eq!(
        (again_by_it, entries, events),
        (runs, Vec::new(), Vec::new())
    );
    let lease = again(&mut s, &first);
    let error = RunError {
        code: Some("ironflowx.unknown_outcome".into()),
        message:
            r#"step 1 "email" is once, and an earlier execution began it with no outcome recorded"#
                .into(),
        step: step_ref(1, "email"),
    };
    let failed = Outcome::StepBegun(Begun::Failed {
        error: error.clone(),
    });
    let (outcome, entries, events) = s
        .run_cmd(begin_with(&lease, 1, "email", false, None), &key(1))
        .unwrap()
        .into_parts();
    let run = the_run(&s);
    assert_eq!(
        s.step(run.id, 1).unwrap().failures,
        0,
        "engine failure spends no attempt"
    );
    assert_eq!(outcome, failed);
    assert!(events.is_empty());
    assert_eq!(
        entries,
        vec![
            Entry::StepFailed {
                run: run.id,
                position: 1,
                error: error.clone(),
            },
            Entry::LeaseRenewed {
                run: run.id,
                lease_until: Timestamp::from_millis(s.time + 60_000),
            },
        ]
    );
    assert_eq!(
        (run.status, run.step, run.error.as_ref()),
        (Status::Running, None, Some(&error))
    );
    assert_eq!(s.step(run.id, 1).unwrap().error.as_ref(), Some(&error));
    let next = s.outcome(begin(&lease, 2, "check"), &key(1)).unwrap();
    assert_eq!(
        next,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    let lease = again(&mut s, &lease);
    for (cmd, answer) in [
        (begin_with(&lease, 1, "email", true, None), failed),
        (
            complete_step(&lease, 1, b"1"),
            Outcome::StepFailed {
                error: error.clone(),
            },
        ),
    ] {
        let (outcome, entries, _) = s.run_cmd(cmd.clone(), &key(1)).unwrap().into_parts();
        assert_eq!((outcome, entries), (answer, Vec::new()), "{cmd:?}");
    }
}

/// The edges no other test reaches: 10 triggers are taken; a claim's lease runs the length it
/// asks for, renewed after a third of it; a pair's name and label each meet the name rule; a step
/// input of 65,536 bytes is taken and one byte more is refused before the fence.
#[test]
fn the_edges_of_a_put_a_claim_and_a_step_input() {
    use ironflowx_core::limits::MAX_STEP_INPUT_BYTES;
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let ten = Definition {
        triggers: (0..10).map(|i| format!("e.{i}")).collect(),
        ..definition()
    };
    let put = s.outcome(Command::PutFunction(ten), &key(1)).unwrap();
    assert!(matches!(put, Outcome::FunctionPut { changed: true, .. }));
    assert_eq!(s.functions["charge"].definition.triggers.len(), 10);
    for pair in ["char ge@v1", "charge@v 1", "charge@é", "@v1", "charge@"] {
        let refused = s.outcome(claim(&[pair]), &key(1)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid, "{pair}");
    }
    s.outcome(start(), &key(1)).unwrap();
    let cmd = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(30),
        wait_seconds: None,
    };
    let Outcome::Claimed(Some(claim)) = s.outcome(cmd, &key(1)).unwrap() else {
        panic!("a claim");
    };
    assert_eq!(claim.lease_until, Timestamp::from_millis(T + 30_000));
    assert_eq!(claim.renew_after_seconds, 10);
    assert_eq!(
        s.runs.values().next().unwrap().lease_until,
        Some(claim.lease_until)
    );
    let lease = claim.lease.to_string();
    let input = |len: usize| Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: "a".into(),
        once: false,
        input: Some(format!("\"{}\"", "x".repeat(len - 2)).into_bytes()),
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let refused = s
        .outcome(input(MAX_STEP_INPUT_BYTES + 1), &key(2))
        .unwrap_err();
    assert_eq!(
        (refused.kind(), refused.message(), refused.reason()),
        (
            ErrorKind::Invalid,
            "step input exceeds 65536 bytes",
            Some("value_too_large")
        ),
        "before the fence, which would answer another key"
    );
    let begun = s.outcome(input(MAX_STEP_INPUT_BYTES), &key(1)).unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    assert_eq!(
        s.steps
            .values()
            .next()
            .unwrap()
            .input
            .as_ref()
            .map(Vec::len),
        Some(MAX_STEP_INPUT_BYTES)
    );
}

/// Past the last run sequence, or the last execution number, a start and a claim are refused, and
/// nothing is drawn or appended.
#[test]
fn sequences_and_execution_numbers_run_out_refused() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let run = s.runs.values_mut().next().unwrap();
    run.sequence = u64::MAX;
    run.execution = u32::MAX;
    let drawn = s.drawn;
    let refused = s.outcome(start(), &key(1)).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.message()),
        (ErrorKind::Invalid, "run sequences are used up")
    );
    assert_eq!(s.drawn, drawn);
    let refused = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.message()),
        (ErrorKind::Invalid, "execution numbers are used up")
    );
    assert_eq!(s.runs.values().next().unwrap().status, Status::Queued);
}

/// RUN-10 in `decide`: a claim asks the store at the event clock's `now`, so a run due later is
/// not taken a millisecond before its due time, and is at it.
#[test]
fn a_claim_takes_no_run_before_it_is_due() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    s.outcome(start(), &key(1)).unwrap();
    // Due later than now; no command of this slice makes one, a retry will.
    s.runs.values_mut().next().unwrap().due_at = Some(Timestamp::from_millis(T + 1_000));
    s.time = T + 999;
    assert_eq!(
        s.outcome(claim(&["charge@v1"]), &key(1)),
        Ok(Outcome::Claimed(None))
    );
    s.time = T + 1_000;
    let taken = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap();
    assert!(matches!(taken, Outcome::Claimed(Some(_))), "{taken:?}");
}

// ---- Definitions: every rule, replace, list ----

fn put_def(s: &mut Store, d: Definition) -> Result<Outcome, Refusal> {
    s.outcome(Command::PutFunction(d), &key(1))
}

fn named_fn(name: &str, triggers: &[&str]) -> Definition {
    Definition {
        name: name.into(),
        triggers: triggers.iter().map(|t| (*t).to_owned()).collect(),
        ..definition()
    }
}

/// Each limit of the Functions table at its edge, taken, and one past it, refused with a message
/// that names the rule.
#[test]
fn each_policy_field_and_label_is_taken_at_its_edge_and_refused_past_it() {
    let with = |f: fn(&mut Definition)| {
        let mut d = definition();
        f(&mut d);
        d
    };
    let taken = [
        with(|d| d.code = "x".repeat(128)),
        with(|d| d.max_attempts = Some(1)),
        with(|d| d.max_attempts = Some(100)),
        with(|d| d.first_delay_seconds = Some(1)),
        // Above the default longest delay, which is not checked: only two fields put are.
        with(|d| d.first_delay_seconds = Some(3_600)),
        with(|d| d.max_delay_seconds = Some(1)),
        with(|d| d.max_delay_seconds = Some(86_400)),
        with(|d| (d.first_delay_seconds, d.max_delay_seconds) = (Some(60), Some(60))),
    ];
    for d in taken {
        let mut s = Store::default();
        let put = put_def(&mut s, d.clone());
        assert!(
            matches!(put, Ok(Outcome::FunctionPut { changed: true, .. })),
            "{d:?}: {put:?}"
        );
        assert_eq!(s.functions["charge"].definition, d, "stored as put");
    }
    let labels = "is 1 to 128 bytes of letters, digits, '.', '_' and '-'";
    let refused = [
        (
            with(|d| d.code = "x".repeat(129)),
            format!("a code label {labels}"),
        ),
        (
            with(|d| d.max_attempts = Some(0)),
            "max_attempts is 1 to 100".into(),
        ),
        (
            with(|d| d.max_attempts = Some(101)),
            "max_attempts is 1 to 100".into(),
        ),
        (
            with(|d| d.first_delay_seconds = Some(0)),
            "first_delay_seconds is 1 to 3600".into(),
        ),
        (
            with(|d| d.first_delay_seconds = Some(3_601)),
            "first_delay_seconds is 1 to 3600".into(),
        ),
        (
            with(|d| d.max_delay_seconds = Some(0)),
            "max_delay_seconds is 1 to 86400".into(),
        ),
        (
            with(|d| d.max_delay_seconds = Some(86_401)),
            "max_delay_seconds is 1 to 86400".into(),
        ),
        (
            with(|d| (d.first_delay_seconds, d.max_delay_seconds) = (Some(60), Some(59))),
            "max_delay_seconds may not be below first_delay_seconds".into(),
        ),
    ];
    for (d, message) in refused {
        let mut s = Store::default();
        let r = put_def(&mut s, d.clone()).unwrap_err();
        assert_eq!(
            (r.kind(), r.message()),
            (ErrorKind::Invalid, message.as_str()),
            "{d:?}"
        );
    }
}

/// A stored definition holds only the policy fields that were put (D99), and a put replaces the
/// whole definition: a field left out of the second put is gone.
#[test]
fn a_put_stores_only_the_policy_it_was_given_and_replaces_the_rest() {
    let mut s = Store::default();
    let first = Definition {
        triggers: vec!["order.placed".into()],
        max_attempts: Some(5),
        first_delay_seconds: Some(2),
        max_delay_seconds: Some(30),
        ..definition()
    };
    put_def(&mut s, first).unwrap();
    let second = Definition {
        code: "v2".into(),
        first_delay_seconds: Some(7),
        ..definition()
    };
    let (_, entries, _) = s
        .run_cmd(Command::PutFunction(second.clone()), &key(2))
        .unwrap()
        .into_parts();
    assert_eq!(entries, [Entry::FunctionPut(second.clone())]);
    let stored = &s.functions["charge"];
    // The first put's max_attempts and max_delay_seconds are gone.
    assert_eq!(stored.definition, second);
    assert_eq!(stored.put_by, key(2));
}

/// At most 20 functions per event name: the 21st is refused with a hint that names the event; one
/// of the 20 put again with new code, or another function triggered by another name, is taken. A
/// function counts once however it is put.
#[test]
fn an_event_name_triggers_at_most_20_functions() {
    let mut s = Store::default();
    for i in 0..20 {
        put_def(&mut s, named_fn(&format!("f{i:02}"), &["order.placed"])).unwrap();
    }
    let refusals = [
        named_fn("late", &["order.placed"]),
        named_fn("late", &["order.paid", "order.placed"]),
    ];
    for d in refusals {
        let r = put_def(&mut s, d.clone()).unwrap_err();
        assert_eq!(
            (r.kind(), r.message(), r.hint()),
            (
                ErrorKind::ResourceExhausted,
                "an event name triggers at most 20 functions",
                Some(
                    "\"order.placed\" triggers 20 other functions already: put 1 of them without it first"
                )
            ),
            "{d:?}"
        );
    }
    // An existing function that is not among the 20 may not join them either.
    put_def(&mut s, named_fn("late", &["order.paid"])).unwrap();
    let r = put_def(&mut s, named_fn("late", &["order.placed"])).unwrap_err();
    assert_eq!(r.kind(), ErrorKind::ResourceExhausted);
    let again = Definition {
        code: "v2".into(),
        ..named_fn("f07", &["order.placed"])
    };
    let put = put_def(&mut s, again).unwrap();
    assert!(matches!(put, Outcome::FunctionPut { changed: true, .. }));
    // One of the 20 leaves, and another takes its place.
    put_def(&mut s, named_fn("f00", &[])).unwrap();
    put_def(&mut s, named_fn("late", &["order.placed"])).unwrap();
    assert_eq!(s.triggered_by("order.placed", "").unwrap(), 20);
}

/// At most 1,000 functions per environment: the 1,001st is refused; one of the 1,000 is still put
/// again, changed.
#[test]
fn an_environment_holds_at_most_1000_functions() {
    let mut s = Store::default();
    for i in 0..1_000 {
        put_def(&mut s, named_fn(&format!("f{i:04}"), &[])).unwrap();
    }
    let r = put_def(&mut s, named_fn("one-more", &[])).unwrap_err();
    assert_eq!(
        (r.kind(), r.message(), r.hint()),
        (
            ErrorKind::ResourceExhausted,
            "an environment holds at most 1000 functions",
            None
        )
    );
    let changed = Definition {
        code: "v2".into(),
        ..named_fn("f0999", &[])
    };
    let put = put_def(&mut s, changed).unwrap();
    assert!(matches!(put, Outcome::FunctionPut { changed: true, .. }));
    assert_eq!(s.functions["f0999"].definition.code, "v2");
}

fn token(n: u8) -> ironflowx_core::IncarnationToken {
    format!("{n:032x}").parse().unwrap()
}

fn names(page: &ironflowx_execution::FunctionPage) -> Vec<&str> {
    let names = page.functions.iter().map(|f| f.definition.name.as_str());
    names.collect()
}

fn with_functions(n: usize) -> Store {
    let mut s = Store::default();
    for i in 0..n {
        put_def(&mut s, named_fn(&format!("f.{i:03}"), &[])).unwrap();
    }
    s
}

fn page(s: &Store, limit: Option<u32>, cursor: Option<&str>) -> ironflowx_execution::FunctionPage {
    let limit = limit.map(|l| std::num::NonZeroU32::new(l).unwrap());
    ironflowx_execution::list_functions(&s.tables, token(1), limit, cursor).unwrap()
}

/// Functions list by name, page by page; the last page, full or not, has no cursor, and an empty
/// environment lists none.
#[test]
fn functions_list_by_name_page_by_page() {
    let mut s = Store::default();
    let empty = page(&s, None, None);
    assert_eq!((empty.functions.len(), empty.next), (0, None));
    for name in ["c", "a", "b"] {
        put_def(&mut s, named_fn(name, &[])).unwrap();
    }
    let first = page(&s, Some(2), None);
    assert_eq!(names(&first), ["a", "b"]);
    assert_eq!(first.next, Some(format!("{}.b", token(1))));
    let second = page(&s, Some(2), first.next.as_deref());
    assert_eq!((names(&second), second.next.clone()), (vec!["c"], None));
    let full = page(&s, Some(3), None);
    assert_eq!(
        (names(&full), full.next.clone()),
        (vec!["a", "b", "c"], None)
    );
    // A page holds each function as stored.
    assert_eq!(first.functions[0], s.functions["a"]);
}

#[test]
fn the_function_page_limit_defaults_to_20_and_clamps_at_200() {
    let s = with_functions(250);
    assert_eq!(page(&s, None, None).functions.len(), 20);
    assert_eq!(page(&s, Some(200), None).functions.len(), 200);
    assert_eq!(page(&s, Some(201), None).functions.len(), 200);
    assert_eq!(page(&s, Some(500), None).functions.len(), 200);
    assert_eq!(page(&s, Some(1), None).functions.len(), 1);
}

/// A cursor names the last function returned, so a page goes on after it whatever is put since:
/// a name before it is not listed, one after it is.
#[test]
fn a_function_cursor_is_stable_while_functions_are_put() {
    let mut s = with_functions(4);
    let first = page(&s, Some(2), None);
    assert_eq!(names(&first), ["f.000", "f.001"]);
    put_def(&mut s, named_fn("f.0005", &[])).unwrap();
    put_def(&mut s, named_fn("f.004", &[])).unwrap();
    let second = page(&s, Some(2), first.next.as_deref());
    assert_eq!(names(&second), ["f.002", "f.003"]);
    let third = page(&s, Some(2), second.next.as_deref());
    assert_eq!((names(&third), third.next.clone()), (vec!["f.004"], None));
    // A cursor past every name lists nothing.
    let past = format!("{}.zzz", token(1));
    assert_eq!(page(&s, None, Some(&past)).functions.len(), 0);
}

#[test]
fn a_function_cursor_that_does_not_decode_or_names_another_incarnation_is_invalid() {
    let s = with_functions(3);
    let next = page(&s, Some(1), None).next.expect("more pages");
    let other = ironflowx_execution::list_functions(
        &s.tables,
        token(2),
        std::num::NonZeroU32::new(1),
        None,
    )
    .unwrap()
    .next
    .expect("more pages");
    let bad = [
        String::new(),
        "not-a-token".into(),
        format!("{}", token(1)),
        format!("{}.", token(1)),
        format!("{}.a@b", token(1)),
        format!("{}.{}", token(1), "x".repeat(129)),
        format!("+{next}"),
        format!("0{next}"),
        format!("{:031x}.f.000", 1),
        other,
    ];
    for cursor in &bad {
        match ironflowx_execution::list_functions(&s.tables, token(1), None, Some(cursor)) {
            Err(Error::Refused(r)) => assert_eq!(
                (r.kind(), r.message()),
                (ErrorKind::Invalid, "invalid cursor"),
                "{cursor:?}"
            ),
            other => panic!("expected invalid for {cursor:?}, got {other:?}"),
        }
    }
    // The token as it prints, in lower case, only.
    let lettered = token(0xab);
    let upper = format!("{}.f.000", lettered.to_string().to_uppercase());
    let listed = ironflowx_execution::list_functions(&s.tables, lettered, None, Some(&upper));
    let Err(Error::Refused(r)) = listed else {
        panic!("an upper-case token was taken: {listed:?}");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::Invalid, "invalid cursor")
    );
    let lower = format!("{lettered}.f.000");
    assert!(ironflowx_execution::list_functions(&s.tables, lettered, None, Some(&lower)).is_ok());
    // A name of 128 bytes, the longest, is a cursor.
    let longest = format!("{}.{}", token(1), "x".repeat(128));
    assert_eq!(page(&s, None, Some(&longest)).functions.len(), 0);
}

/// The store, with one of its reads failing.
struct Failing<'a> {
    store: &'a Store,
    read: &'a str,
}

impl Failing<'_> {
    fn fail<T>(&self, read: &str, ok: Result<T, String>) -> Result<T, String> {
        if read == self.read {
            return Err(format!("{read} failed"));
        }
        ok
    }
}

impl ExecutionView for Failing<'_> {
    type Error = String;

    fn function(&self, name: &str) -> Result<Option<Function>, String> {
        self.fail("function", self.store.function(name))
    }

    fn triggered_by(&self, event: &str, other_than: &str) -> Result<u64, String> {
        let ok = self.store.triggered_by(event, other_than);
        self.fail("triggered_by", ok)
    }

    fn function_count(&self) -> Result<u64, String> {
        self.fail("function_count", self.store.function_count())
    }

    fn functions_after(&self, after: Option<&str>, limit: u32) -> Result<Vec<Function>, String> {
        let ok = self.store.functions_after(after, limit);
        self.fail("functions_after", ok)
    }

    fn run(&self, id: RunId) -> Result<Option<Run>, String> {
        self.fail("run", self.store.run(id))
    }

    fn started(&self, key: &str) -> Result<Option<(RunId, String)>, String> {
        self.fail("started", self.store.started(key))
    }

    fn runs_before(
        &self,
        function: Option<&str>,
        code: Option<&str>,
        status: Option<Status>,
        event: Option<EventId>,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, String> {
        let ok = self
            .store
            .runs_before(function, code, status, event, before, limit);
        self.fail("runs_before", ok)
    }

    fn recorded_origin(&self, run: RunId, position: u32) -> Result<Option<RunId>, String> {
        self.fail("recorded_origin", self.store.recorded_origin(run, position))
    }

    fn step(&self, run: RunId, position: u32) -> Result<Step, String> {
        self.fail("step", self.store.step(run, position))
    }

    fn triggered(&self, event: &str) -> Result<Vec<ironflowx_execution::Triggered>, String> {
        self.fail("triggered", self.store.triggered(event))
    }

    fn run_event(&self, id: EventId) -> Result<Event, String> {
        self.fail("run_event", self.store.run_event(id))
    }

    fn last_run_sequence(&self) -> Result<u64, String> {
        self.fail("last_run_sequence", self.store.last_run_sequence())
    }

    fn claimable(
        &self,
        pairs: &[(String, String)],
        now: Timestamp,
        opened: Timestamp,
        skip: u32,
    ) -> Result<Option<Run>, String> {
        self.store.claimable(pairs, now, opened, skip)
    }

    fn journal_rows(
        &self,
        run: RunId,
        position: Option<u32>,
        after: u32,
        budget: &mut PageBudget,
    ) -> Result<Vec<JournalRow>, String> {
        let ok = self.store.journal_rows(run, position, after, budget);
        self.fail("journal_rows", ok)
    }

    fn held(
        &self,
        function: &str,
        code: &str,
        now: Timestamp,
        opened: Timestamp,
    ) -> Result<u64, String> {
        self.fail("held", self.store.held(function, code, now, opened))
    }

    fn queued_because(&self, run: RunId) -> Result<QueuedBecause, String> {
        self.fail("queued_because", self.store.queued_because(run))
    }

    /// With a `read` of `journal_length=<n>`, every run's journal is `n` entries long; with
    /// `journal_offset=<n>`, `n` entries longer than the store's; with `journal_full=<runs>`, each
    /// of those comma-separated runs' is full and every other's the store's.
    fn journal_length(&self, run: RunId) -> Result<u32, String> {
        if let Some(full) = self.read.strip_prefix("journal_full=") {
            if full.split(',').any(|f| f == run.to_string()) {
                return Ok(u32::MAX);
            }
            return self.store.journal_length(run);
        }
        if let Some(n) = self.read.strip_prefix("journal_length=") {
            return Ok(n.parse().expect("a journal length"));
        }
        if let Some(n) = self.read.strip_prefix("journal_offset=") {
            let n: u32 = n.parse().expect("a journal offset");
            return Ok(self.store.journal_length(run)? + n);
        }
        self.fail("journal_length", self.store.journal_length(run))
    }

    fn journal_before(
        &self,
        run: RunId,
        through: u32,
        positions: &[u32],
    ) -> Result<JournalBefore, String> {
        let ok = self.store.journal_before(run, through, positions);
        self.fail("journal_before", ok)
    }

    fn deadlines(&self, limit: u32) -> Result<Vec<(RunId, Timestamp)>, String> {
        self.fail("deadlines", self.store.deadlines(limit))
    }

    fn step_deadlines(
        &self,
        now: Timestamp,
        opened: Timestamp,
        limit: u32,
    ) -> Result<Vec<(RunId, u32, Timestamp)>, String> {
        let ok = self.store.step_deadlines(now, opened, limit);
        self.fail("step_deadlines", ok)
    }
}

/// A read the caps or a page need that fails is the store's error, never a put that passes a cap
/// or an empty page.
#[test]
fn a_failed_read_of_the_caps_or_a_page_is_the_stores_error() {
    let s = with_functions(1);
    let new = Command::PutFunction(named_fn("new", &["order.placed"]));
    for read in ["function_count", "triggered_by"] {
        let view = Failing { store: &s, read };
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::empty(),
        };
        let decided = decide(&view, &new, &key(1), now(T), now(T), draws);
        assert_eq!(decided, Err(Error::Store(format!("{read} failed"))));
    }
    let view = Failing {
        store: &s,
        read: "functions_after",
    };
    let page = ironflowx_execution::list_functions(&view, token(1), None, None);
    assert_eq!(page, Err(Error::Store("functions_after failed".into())));
}

/// A fire whose read of the step deadlines, or of a due step's function for its policy, fails is
/// the store's error, never a fire that found nothing due or took the step as on its last attempt.
#[test]
fn a_failed_read_of_the_step_deadlines_is_the_stores_error() {
    let (s, _) = timed_step(30, Some(3));
    for read in ["step_deadlines", "function"] {
        let view = Failing { store: &s, read };
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::empty(),
        };
        let limit = ironflowx_execution::FireLimit::new(500).unwrap();
        let decided = decide(
            &view,
            &Command::Fire { limit },
            &key(9),
            // Due: the claim's 60 s lease protects the 30 s deadline until then.
            now(T + 60_000),
            now(T),
            draws,
        );
        assert_eq!(decided, Err(Error::Store(format!("{read} failed"))));
    }
}

/// A store already over a cap, as a log written before the caps replays. Over a name's cap: a put
/// that leaves the name over it is refused, one of those already there included, while an
/// identical put, or one that lets the name go, is taken. Over the environment's cap: no new
/// function is taken, while one already there still changes, which leaves it over the cap.
#[test]
fn a_store_already_over_a_cap_takes_no_put_that_adds_to_it() {
    let mut s = Store::default();
    for i in 0..21 {
        let d = named_fn(&format!("f{i:02}"), &["order.placed"]);
        let f = Function {
            definition: d,
            put_at: Timestamp::from_millis(T),
            put_by: key(1),
        };
        s.functions.insert(f.definition.name.clone(), f);
    }
    let changed = Definition {
        code: "v2".into(),
        ..named_fn("f00", &["order.placed"])
    };
    // The hint counts the other functions the event triggers, and how many of them must go.
    let r = put_def(&mut s, changed).unwrap_err();
    let hint =
        "\"order.placed\" triggers 20 other functions already: put 1 of them without it first";
    assert_eq!(
        (r.kind(), r.hint()),
        (ErrorKind::ResourceExhausted, Some(hint))
    );
    let late = put_def(&mut s, named_fn("late", &["order.placed"])).unwrap_err();
    let hint =
        "\"order.placed\" triggers 21 other functions already: put 2 of them without it first";
    assert_eq!(
        (late.kind(), late.hint()),
        (ErrorKind::ResourceExhausted, Some(hint))
    );
    let same = put_def(&mut s, named_fn("f00", &["order.placed"])).unwrap();
    assert!(matches!(same, Outcome::FunctionPut { changed: false, .. }));
    let freed = put_def(&mut s, named_fn("f00", &[])).unwrap();
    assert!(matches!(freed, Outcome::FunctionPut { changed: true, .. }));
    assert_eq!(s.functions["f00"].definition.triggers, Vec::<String>::new());
    // Over the environment's cap too: no new function, while one already there still changes.
    for i in 0..980 {
        let d = named_fn(&format!("g{i:03}"), &[]);
        let f = Function {
            definition: d,
            put_at: Timestamp::from_millis(T),
            put_by: key(1),
        };
        s.functions.insert(f.definition.name.clone(), f);
    }
    assert_eq!(s.functions.len(), 1_001);
    let r = put_def(&mut s, named_fn("new", &[])).unwrap_err();
    assert_eq!(
        (r.kind(), r.message()),
        (
            ErrorKind::ResourceExhausted,
            "an environment holds at most 1000 functions"
        )
    );
    let changed = Definition {
        code: "v2".into(),
        ..named_fn("g000", &[])
    };
    let put = put_def(&mut s, changed).unwrap();
    assert!(matches!(put, Outcome::FunctionPut { changed: true, .. }));
    assert_eq!(s.functions["g000"].definition.code, "v2");
}

/// The hint names the event that is full, as sent: another name than the usual one, with a quote,
/// a backslash and a letter outside ASCII, quoted and escaped as Rust's `Debug` prints it.
#[test]
fn the_hint_names_the_full_event_whatever_it_is() {
    let event = "commande.\"passée\\";
    let mut s = Store::default();
    for i in 0..20 {
        put_def(&mut s, named_fn(&format!("f{i:02}"), &[event])).unwrap();
    }
    let r = put_def(&mut s, named_fn("late", &[event])).unwrap_err();
    let hint = r#""commande.\"passée\\" triggers 20 other functions already: put 1 of them without it first"#;
    assert_eq!(r.hint(), Some(hint));
}

/// Which cap answers when more than one would: the environment's first, with no hint; then the
/// first full trigger in name order.
#[test]
fn the_environments_cap_answers_first_then_the_first_full_name() {
    let mut s = Store::default();
    for (i, event) in ["b.full", "a.full"].iter().enumerate() {
        for j in 0..20 {
            put_def(&mut s, named_fn(&format!("f{i}{j:02}"), &[event])).unwrap();
        }
    }
    let both = named_fn("late", &["b.full", "a.full"]);
    let r = put_def(&mut s, both.clone()).unwrap_err();
    let hint = "\"a.full\" triggers 20 other functions already: put 1 of them without it first";
    assert_eq!(r.hint(), Some(hint));
    for i in 0..960 {
        put_def(&mut s, named_fn(&format!("g{i:03}"), &[])).unwrap();
    }
    assert_eq!(s.functions.len(), 1_000);
    let r = put_def(&mut s, both).unwrap_err();
    assert_eq!(
        (r.kind(), r.message(), r.hint()),
        (
            ErrorKind::ResourceExhausted,
            "an environment holds at most 1000 functions",
            None
        )
    );
}

fn event_id(n: u16) -> EventId {
    format!("0190b5f0-0000-7000-8000-{n:012}").parse().unwrap()
}

/// An event of `name`, stored, as event rules would have stored it.
fn stored_event(s: &mut Store, n: u16, name: &str) -> ironflowx_execution::NewEvent {
    let new = ironflowx_execution::NewEvent {
        content_type: None,
        sequence: u64::from(n),
        id: event_id(n),
        name: name.into(),
        data: br#"{"n":  1}"#.to_vec(),
        metadata: Some(b"{}".to_vec()),
        version: 3,
        idempotency_key: Some(format!("k-{n}")),
    };
    let event = Event {
        content_type: None,
        sequence: new.sequence,
        id: new.id,
        name: new.name.clone(),
        data: new.data.clone(),
        metadata: new.metadata.clone(),
        version: new.version,
        idempotency_key: new.idempotency_key.clone(),
        time: Timestamp::from_millis(s.time),
        emitted_by: key(2),
    };
    s.events.insert(new.id.to_string(), event);
    new
}

impl Store {
    /// Runs `trigger` over `events`, as the ledger does in an emit's decision, and folds the
    /// runs as attributed to `by`.
    fn trigger(
        &mut self,
        events: &[ironflowx_execution::NewEvent],
        by: &Emitter,
    ) -> Result<Vec<Entry>, Refusal> {
        let drawn = std::cell::Cell::new(self.drawn);
        let mut ids = std::iter::from_fn(|| {
            let i = drawn.replace(drawn.get() + 1);
            Some(
                format!("0190b5f0-0000-7000-8000-{:012}", i + 100)
                    .parse()
                    .unwrap(),
            )
        });
        let draws = Draws {
            run_ids: &mut ids,
            retry_jitter: &mut std::iter::repeat(32_768),
        };
        let entries = ironflowx_execution::trigger(&self.tables, events, now(self.time), draws);
        self.drawn = drawn.get();
        let entries = entries.map_err(|e| match e {
            Error::Refused(r) => r,
            Error::Store(e) => panic!("the store failed: {e}"),
        })?;
        let stored: Vec<Stored> = entries.iter().cloned().map(Stored::from).collect();
        fold(
            &mut self.tables,
            &stored,
            Timestamp::from_millis(self.time),
            by,
        )
        .unwrap();
        Ok(entries)
    }
}

/// D100, RUN-6: each new event, in order, creates one run of each function its name triggers, in
/// function-name order, naming the event, after the last run sequence; a function of another
/// event, or of none, gets none. The runs are queued, due at once and created by the emit's
/// attribution (TEN-6).
#[test]
fn each_event_creates_a_run_of_each_function_it_triggers_in_name_order() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    for (name, triggers) in [
        ("b", &["x"][..]),
        ("a", &["x", "y"]),
        ("c", &["y"]),
        ("d", &[]),
        ("e", &["z"]),
    ] {
        put_def(&mut s, named_fn(name, triggers)).unwrap();
    }
    // A run already: sequences go on from it.
    s.outcome(start_with("d", None, None), &key(1)).unwrap();
    let events = [stored_event(&mut s, 1, "x"), stored_event(&mut s, 2, "y")];
    let drawn = s.drawn;
    let entries = s.trigger(&events, &key(2)).unwrap();
    let made: Vec<_> = entries
        .iter()
        .map(|e| match e {
            Entry::RunCreated {
                sequence,
                function,
                origin,
                ..
            } => (*sequence, function.as_str(), origin.clone()),
            other => panic!("only runs: {other:?}"),
        })
        .collect();
    let of = |n| Origin::Event(event_id(n));
    assert_eq!(
        made,
        [
            (2, "a", of(1)),
            (3, "b", of(1)),
            (4, "a", of(2)),
            (5, "c", of(2))
        ]
    );
    assert_eq!(s.drawn, drawn + 4, "one run ID per run");
    let Entry::RunCreated { run, .. } = &entries[0] else {
        unreachable!()
    };
    let run = s.runs.get(&run.to_string()).unwrap();
    assert_eq!(
        (run.status, run.due_at, &run.created_by, run.code.as_str()),
        (
            Status::Queued,
            Some(Timestamp::from_millis(T)),
            &key(2),
            "v1"
        )
    );
    assert_eq!(s.trigger(&[], &key(2)).unwrap(), Vec::new());
    assert_eq!(s.drawn, drawn + 4, "no event, no draw");
}

/// A claim of a run an event created carries the event whole, as stored, in place of an input.
#[test]
fn a_claim_of_a_triggered_run_carries_its_event_whole() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &["order.placed"])).unwrap();
    let new = stored_event(&mut s, 7, "order.placed");
    s.trigger(&[new], &key(2)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    let event = s.events.get(&event_id(7).to_string()).unwrap().clone();
    assert_eq!(claim.origin, Origin::Event(event));
}

/// Past the last run sequence, an event's runs are refused before any run ID is drawn.
#[test]
fn an_events_runs_past_the_last_sequence_are_refused() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &["order.placed"])).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    s.runs.values_mut().next().unwrap().sequence = u64::MAX;
    let new = stored_event(&mut s, 1, "order.placed");
    let drawn = s.drawn;
    let refused = s.trigger(&[new], &key(2)).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.message()),
        (ErrorKind::Invalid, "run sequences are used up")
    );
    assert_eq!(s.drawn, drawn);
}

/// A read an event's runs, or a claim of one, need that fails is the store's error.
#[test]
fn a_failed_read_of_triggers_or_of_a_runs_event_is_the_stores_error() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &["order.placed"])).unwrap();
    let new = stored_event(&mut s, 1, "order.placed");
    for read in ["triggered", "last_run_sequence"] {
        let view = Failing { store: &s, read };
        let draws = Draws {
            run_ids: &mut std::iter::once("0190b5f0-0000-7000-8000-000000000123".parse().unwrap()),
            retry_jitter: &mut std::iter::empty(),
        };
        let made = ironflowx_execution::trigger(&view, std::slice::from_ref(&new), now(T), draws);
        assert_eq!(made, Err(Error::Store(format!("{read} failed"))));
    }
    s.trigger(&[new], &key(2)).unwrap();
    let view = Failing {
        store: &s,
        read: "run_event",
    };
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let claimed = decide(
        &view,
        &claim(&["charge@v1"]),
        &key(1),
        now(T),
        now(T),
        draws,
    );
    assert_eq!(claimed, Err(Error::Store("run_event failed".into())));
}

fn heartbeat(leases: &[&str]) -> Command {
    Command::Heartbeat {
        leases: leases.iter().map(|l| (*l).to_owned()).collect(),
    }
}

fn release(lease: &str) -> Command {
    Command::Release {
        lease: lease.to_owned(),
    }
}

fn the_run(s: &Store) -> Run {
    s.runs.values().next().expect("a run").clone()
}

/// The store's one run as `GetRun` reads it: with its open step's deadline and its journal length,
/// which the tables do not keep.
fn the_run_read(s: &Store) -> Run {
    get_run(&s.tables, &the_run(s).id.to_string()).unwrap()
}

/// A claim of "charge" by `by`, 10 seconds long: its lease, if it took a run.
fn claim_10(s: &mut Store, by: &Emitter) -> Option<Lease> {
    let cmd = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    match s.outcome(cmd, by).unwrap() {
        Outcome::Claimed(claim) => claim.map(|c| c.lease),
        other => panic!("a claim answered {other:?}"),
    }
}

/// A store whose one run has lost `n` leases in a row, each 10 seconds long, and is held by its
/// last claim, of key 2: that claim's lease. The clock is at that claim.
fn lost(n: u32) -> (Store, Lease) {
    let (mut s, mut lease) = claimed();
    for _ in 0..n {
        s.time += 60_000;
        lease = claim_10(&mut s, &key(2)).expect("a lapsed lease is taken");
    }
    (s, lease)
}

/// RUN-8, RUN-9: a run whose lease's deadline has passed is claimed again, by another key, as the
/// next execution, counting one lost lease; not a millisecond before. The superseded execution's
/// calls are refused, and the new one's accepted.
#[test]
fn a_lapsed_lease_is_claimed_again_counting_one_lost_lease() {
    let (mut s, first) = claimed();
    let first = first.to_string();
    s.time += 59_999;
    assert_eq!(claim_10(&mut s, &key(2)), None, "the lease holds");
    s.time += 1;
    let decision = s.run_cmd(claim(&["charge@v1"]), &key(2)).unwrap();
    let (outcome, entries, events) = decision.into_parts();
    let run = the_run(&s);
    let Outcome::Claimed(Some(claim)) = outcome else {
        panic!("a claim: {outcome:?}");
    };
    assert_eq!(
        claim.lease,
        Lease {
            run: run.id,
            execution: 2
        }
    );
    assert!(matches!(
        entries.as_slice(),
        [
            Entry::LeaseLost { lost_leases: 1, .. },
            Entry::Claimed { execution: 2, .. }
        ]
    ));
    assert!(events.is_empty());
    assert_eq!(
        (run.status, run.execution, run.lost_leases, run.claimed_by),
        (Status::Running, 2, 1, Some(key(2)))
    );
    let superseded = s.run_cmd(begin(&first, 1, "a"), &key(1)).unwrap_err();
    let stop = "this execution was superseded: stop working on this run";
    assert_eq!(
        kind_and_hint(&superseded),
        (ErrorKind::Conflict, Some(stop))
    );
    let second = claim.lease.to_string();
    let begun = s.outcome(begin(&second, 1, "a"), &key(2)).unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        })
    );
}

/// RUN-18: after an open, a running run is claimed only once its deadline, and the open's time plus
/// its lease's length, have both been reached; not a millisecond before. The open writes nothing:
/// the run reads as it did.
#[test]
fn an_open_delays_a_claim_of_a_running_run_by_its_lease_length() {
    let (mut s, _) = claimed();
    // The 60 second lease lapsed long ago; the ledger opened at T + 10 minutes.
    s.time = T + 600_000;
    s.opened = s.time;
    let before = the_run(&s);
    s.time += 59_999;
    assert_eq!(
        claim_10(&mut s, &key(2)),
        None,
        "the open protects the lease"
    );
    assert_eq!(the_run(&s), before);
    s.time += 1;
    let taken = claim_10(&mut s, &key(2)).expect("the protection ended");
    assert_eq!((taken.run, taken.execution), (before.id, 2));
    // A lease that lapses after the protection ends is taken at its deadline.
    s.time += 9_999;
    assert_eq!(claim_10(&mut s, &key(1)), None, "its deadline is ahead");
    s.time += 1;
    let taken = claim_10(&mut s, &key(1)).expect("its deadline passed");
    assert_eq!((taken.run, taken.execution), (before.id, 3));
}

/// RUN-9: the tenth lost lease in a row fails the run with `ironflowx.executor_lost`, with its
/// event, its count at 10 and its execution unchanged; the claim goes on to the next run in the
/// same record. A step's output sets the count back to 0.
#[test]
fn the_tenth_lost_lease_fails_the_run_and_the_claim_goes_on() {
    let (mut s, lease) = lost(9);
    let failing = the_run(&s);
    assert_eq!((failing.lost_leases, failing.execution), (9, 10));
    s.time += 10_000;
    let Outcome::RunStarted { run: next, .. } = s.outcome(start(), &key(1)).unwrap() else {
        panic!("a run");
    };
    let decision = s.run_cmd(claim(&["charge@v1"]), &key(3)).unwrap();
    let (outcome, entries, events) = decision.into_parts();
    let Outcome::Claimed(Some(claim)) = outcome else {
        panic!("the next run is claimed: {outcome:?}");
    };
    assert_eq!(claim.lease.run, next, "due at the same time, created later");
    let [
        Entry::LeaseLost {
            run: lost_run,
            lost_leases: 10,
        },
        Entry::RunFailed(failed),
        Entry::Claimed { run: claimed, .. },
    ] = entries.as_slice()
    else {
        panic!("a loss, a failure and a claim: {entries:?}");
    };
    assert_eq!(
        (*lost_run, failed.run(), *claimed),
        (failing.id, failing.id, next)
    );
    let error = RunError {
        code: Some("ironflowx.executor_lost".into()),
        message: "the run lost 10 leases in a row without progress".into(),
        step: None,
    };
    assert_eq!(failed.error(), &error);
    assert_eq!(events.len(), 1, "the failure comes with its event (RUN-2)");
    let run = s.runs[&failing.id.to_string()].clone();
    assert_eq!(
        (run.status, run.execution, run.lost_leases, run.error),
        (Status::Failed, 10, 10, Some(error.clone()))
    );
    assert_eq!(
        (run.ended_at, run.lease_until),
        (Some(Timestamp::from_millis(s.time)), None)
    );
    // Its last execution is told the run has ended.
    let ended = s
        .outcome(begin(&lease.to_string(), 1, "a"), &key(2))
        .unwrap();
    let end = RunEnd {
        run: failing.id,
        status: Status::Failed,
        error: Some(error),
    };
    assert_eq!(ended, Outcome::StepBegun(Begun::Ended(end)));

    // A step's output sets the count back to 0.
    let (mut s, lease) = lost(3);
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "a"), &key(2)).unwrap();
    assert_eq!(the_run(&s).lost_leases, 3, "a begin is no progress");
    s.outcome(complete_step(&lease, 1, b"1"), &key(2)).unwrap();
    assert_eq!(the_run(&s).lost_leases, 0);
}

/// A claim that meets more runs to fail than it may fails 100, appends their failures, and is
/// empty; the next claim fails the rest.
#[test]
fn a_claim_fails_at_most_100_runs() {
    let (mut s, _) = claimed();
    for _ in 0..100 {
        s.outcome(start(), &key(1)).unwrap();
        claim_10(&mut s, &key(1)).expect("a due run");
    }
    // Seeded below the rules: every run has lost 9 leases, and its tenth has lapsed.
    for run in s.runs.values_mut() {
        run.lost_leases = 9;
    }
    s.time += 60_000;
    let (outcome, entries, events) = s
        .run_cmd(claim(&["charge@v1"]), &key(2))
        .unwrap()
        .into_parts();
    assert_eq!(outcome, Outcome::Claimed(None));
    assert_eq!((entries.len(), events.len()), (200, 100));
    let failed = s
        .runs
        .values()
        .filter(|r| r.status == Status::Failed)
        .count();
    assert_eq!(failed, 100);
    let (outcome, entries, _) = s
        .run_cmd(claim(&["charge@v1"]), &key(2))
        .unwrap()
        .into_parts();
    assert_eq!((outcome, entries.len()), (Outcome::Claimed(None), 2));
    assert!(s.runs.values().all(|r| r.status == Status::Failed));
}

/// `Heartbeat`: one record renews every running lease named, to now plus its length; each other
/// lease is its own refusal, in the fence's order, and one named twice, none or 101 is `Invalid`.
#[test]
fn a_heartbeat_renews_each_running_lease_and_refuses_the_rest() {
    let (mut s, current) = claimed();
    let current = current.to_string();
    for _ in 0..3 {
        s.outcome(start(), &key(1)).unwrap();
    }
    let short = claim_10(&mut s, &key(1)).unwrap();
    let released = claim_10(&mut s, &key(1)).unwrap().to_string();
    let ended = claim_10(&mut s, &key(1)).unwrap().to_string();
    s.outcome(complete(&ended, 0), &key(1)).unwrap();
    s.outcome(release(&released), &key(1)).unwrap();
    s.time += 1_000;
    let unknown = "0190b5f0-0000-7000-8000-000000000999.1";
    let short_text = short.to_string();
    let leases = [
        current.as_str(),
        released.as_str(),
        unknown,
        "not-a-lease",
        short_text.as_str(),
        ended.as_str(),
    ];
    let (outcome, entries, _) = s.run_cmd(heartbeat(&leases), &key(1)).unwrap().into_parts();
    let Outcome::Renewed(results) = outcome else {
        panic!("renewals: {outcome:?}");
    };
    // Each to now plus its own length, in input order.
    let until = Timestamp::from_millis(s.time + 60_000);
    let short_until = Timestamp::from_millis(s.time + 10_000);
    assert_eq!((&results[0], &results[4]), (&Ok(until), &Ok(short_until)));
    let refused: Vec<_> = results[1..4]
        .iter()
        .map(|r| kind_and_hint(r.as_ref().unwrap_err()))
        .collect();
    assert_eq!(
        refused,
        [
            (ErrorKind::Conflict, Some("this execution is over")),
            (ErrorKind::NotFound, None),
            (ErrorKind::NotFound, None),
        ]
    );
    let over = (ErrorKind::Conflict, Some("this execution is over"));
    assert_eq!(
        kind_and_hint(results[5].as_ref().unwrap_err()),
        over,
        "an ended run"
    );
    let first = the_run(&s).id;
    assert_eq!(
        entries,
        [
            Entry::LeaseRenewed {
                run: first,
                lease_until: until
            },
            Entry::LeaseRenewed {
                run: short.run,
                lease_until: short_until
            },
        ],
        "both renewals, in one record"
    );
    assert_eq!(the_run(&s).lease_until, Some(until));
    assert_eq!(
        s.runs[&short.run.to_string()].lease_until,
        Some(short_until)
    );
    // Another key's heartbeat renews nothing, and appends nothing.
    let (outcome, entries, _) = s
        .run_cmd(heartbeat(&[&current]), &key(2))
        .unwrap()
        .into_parts();
    let held = (ErrorKind::Conflict, Some("another key holds this lease"));
    let Outcome::Renewed(results) = outcome else {
        panic!("renewals: {outcome:?}");
    };
    assert_eq!(kind_and_hint(results[0].as_ref().unwrap_err()), held);
    assert!(entries.is_empty());
    let leases: Vec<_> = (0..101).map(|i| format!("{i}")).collect();
    let leases: Vec<_> = leases.iter().map(String::as_str).collect();
    for wrong in [&[][..], &[current.as_str(), current.as_str()], &leases] {
        let r = s.run_cmd(heartbeat(wrong), &key(1)).unwrap_err();
        assert_eq!(r.kind(), ErrorKind::Invalid, "{} leases", wrong.len());
    }
    let r = s.run_cmd(heartbeat(&leases[..100]), &key(1)).unwrap();
    let Outcome::Renewed(results) = r.into_parts().0 else {
        panic!("renewals");
    };
    assert_eq!(results.len(), 100, "100 leases are taken");
}

#[test]
fn a_heartbeat_checks_the_batch_before_reading_any_run() {
    let (s, lease) = claimed();
    s.run_reads.set(0);
    let current = lease.to_string();
    let view = Failing {
        store: &s,
        read: "run",
    };
    let decide_heartbeat = |cmd| {
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::empty(),
        };
        decide(&view, &cmd, &key(1), now(T), now(T), draws)
    };
    assert_eq!(
        decide_heartbeat(heartbeat(&[&current])),
        Err(Error::Store("run failed".into())),
    );
    assert_eq!(s.run_reads.replace(0), 1, "a valid heartbeat reads its run");
    let oversized = (1..=101).map(|n| format!("{}.{n}", lease.run)).collect();
    for (leases, message) in [
        (vec![], "a heartbeat names 1 to 100 leases"),
        (vec![current.clone(), current], "a lease is named twice"),
        (oversized, "a heartbeat names 1 to 100 leases"),
    ] {
        let count = leases.len();
        let actual = decide_heartbeat(Command::Heartbeat { leases });
        assert_eq!(s.run_reads.get(), 0, "a malformed heartbeat read a run");
        let Err(Error::Refused(r)) = actual else {
            panic!("heartbeat with {count} leases must be refused before any read: {actual:?}");
        };
        assert_eq!((r.kind(), r.message()), (ErrorKind::Invalid, message));
    }
}

/// `ReleaseRun`: the run is queued, due now, nothing counted; sent again it answers the same and
/// appends nothing. Until the next claim, the released execution's calls fare as "The fence"
/// says; after it, they are superseded. An ended run's release is `Conflict`.
#[test]
fn a_release_makes_the_run_due_now_and_counts_nothing() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "a"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"7"), &key(1)).unwrap();
    s.outcome(begin(&lease, 2, "b"), &key(1)).unwrap();
    s.time += 5_000;
    let (outcome, entries, _) = s.run_cmd(release(&lease), &key(1)).unwrap().into_parts();
    let due_at = Timestamp::from_millis(s.time);
    assert_eq!(outcome, Outcome::Released { due_at });
    assert!(matches!(entries.as_slice(), [Entry::Released { .. }]));
    let run = the_run(&s);
    assert_eq!(
        (run.status, run.due_at, run.lease_until, run.lost_leases),
        (Status::Queued, Some(due_at), None, 0)
    );
    s.time += 1_000;
    let again = s.run_cmd(release(&lease), &key(1)).unwrap().into_parts();
    assert_eq!((again.0, again.1.len()), (Outcome::Released { due_at }, 0));
    let over = (ErrorKind::Conflict, Some("this execution is over"));
    for cmd in [
        begin(&lease, 2, "b"),
        complete_step(&lease, 2, b"1"),
        complete(&lease, 2),
    ] {
        let r = s.run_cmd(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(kind_and_hint(&r), over, "{cmd:?}");
    }
    let recorded = s.outcome(complete_step(&lease, 1, b"8"), &key(1)).unwrap();
    let output = b"7".to_vec();
    assert_eq!(recorded, Outcome::StepCompleted { output });
    // Claimed at once by another key, nothing counted.
    let decision = s.run_cmd(claim(&["charge@v1"]), &key(2)).unwrap();
    let entries = decision.into_parts().1;
    assert!(matches!(
        entries.as_slice(),
        [Entry::Claimed { execution: 2, .. }]
    ));
    assert_eq!(the_run(&s).lost_leases, 0);
    let stop = "this execution was superseded: stop working on this run";
    let r = s.run_cmd(release(&lease), &key(1)).unwrap_err();
    assert_eq!(kind_and_hint(&r), (ErrorKind::Conflict, Some(stop)));
    // An ended run.
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(complete(&lease, 0), &key(1)).unwrap();
    let r = s.run_cmd(release(&lease), &key(1)).unwrap_err();
    assert_eq!(kind_and_hint(&r), over);
}

/// An accepted call that appends renews its lease to now plus its length, even past its deadline
/// when no claim took the run; one that appends nothing does not.
#[test]
fn an_accepted_call_that_appends_renews_its_lease() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let renewed = |entries: &[Entry]| match entries {
        [_, Entry::LeaseRenewed { lease_until, .. }] => Some(*lease_until),
        _ => None,
    };
    s.time += 5_000;
    let entries = s
        .run_cmd(begin(&lease, 1, "a"), &key(1))
        .unwrap()
        .into_parts()
        .1;
    let until = Timestamp::from_millis(s.time + 60_000);
    assert_eq!(renewed(&entries), Some(until));
    s.time += 1_000;
    let entries = s
        .run_cmd(begin(&lease, 1, "a"), &key(1))
        .unwrap()
        .into_parts()
        .1;
    assert!(entries.is_empty(), "a replayed begin appends nothing");
    assert_eq!(the_run(&s).lease_until, Some(until));
    // Late, and nobody took the run.
    s.time += 120_000;
    let entries = s
        .run_cmd(complete_step(&lease, 1, b"1"), &key(1))
        .unwrap()
        .into_parts()
        .1;
    let until = Timestamp::from_millis(s.time + 60_000);
    assert_eq!(renewed(&entries), Some(until));
    assert_eq!(the_run(&s).lease_until, Some(until));
}

/// A store with "charge" and "refund" put, at time `T`.
fn two_functions() -> Store {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &[])).unwrap();
    put_def(&mut s, named_fn("refund", &[])).unwrap();
    s
}

fn started(o: Outcome) -> (RunId, bool) {
    let Outcome::RunStarted { run, duplicate } = o else {
        panic!("a start answers RunStarted: {o:?}");
    };
    (run, duplicate)
}

/// A started run stores its input byte for byte, and a claim carries it; a start without one
/// stores `null`. A start with a key writes the run, then the key, in one decision.
#[test]
fn a_started_run_stores_its_input_and_its_key() {
    let mut s = two_functions();
    let input = br#"{"order":  7, "n": 12345678901234567890}"#;
    let decision = s
        .run_cmd(start_with("charge", Some(input), Some("k-1")), &key(1))
        .unwrap();
    let (outcome, entries, events) = decision.into_parts();
    let (run, duplicate) = started(outcome);
    assert!(!duplicate);
    assert!(events.is_empty(), "a start writes no event (D102)");
    assert_eq!(
        entries,
        [
            Entry::RunCreated {
                run,
                sequence: 1,
                function: "charge".into(),
                code: "v1".into(),
                origin: Origin::Input(input.to_vec()),
            },
            Entry::StartKey {
                key: "k-1".into(),
                run,
            },
        ]
    );
    assert_eq!(s.start_keys["k-1"], run);
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    assert_eq!(claim.origin, Origin::Input(input.to_vec()));
    // No input, no key: null, and the run alone.
    let (_, entries, _) = s
        .run_cmd(start_with("refund", None, None), &key(1))
        .unwrap()
        .into_parts();
    let [Entry::RunCreated { origin, .. }] = entries.as_slice() else {
        panic!("one run, no key: {entries:?}");
    };
    assert_eq!(*origin, Origin::Input(b"null".to_vec()));
}

/// A repeated key with the same function answers the first run, `duplicate`, whatever the input,
/// and appends nothing; with another function it is `Conflict`, and appends nothing. Neither draws
/// a run ID.
#[test]
fn a_start_key_answers_its_first_run_and_names_one_function() {
    let mut s = two_functions();
    let (first, _) = started(
        s.outcome(start_with("charge", Some(b"1"), Some("k-1")), &key(1))
            .unwrap(),
    );
    let drawn = s.drawn;
    let (other_key_holder, _) = started(
        s.outcome(start_with("charge", None, Some("k-2")), &key(2))
            .unwrap(),
    );
    let drawn_after = s.drawn;
    assert_eq!(drawn_after, drawn + 1);
    for (input, by) in [(Some(&b"2"[..]), key(1)), (None, key(2))] {
        let (outcome, entries, _) = s
            .run_cmd(start_with("charge", input, Some("k-1")), &by)
            .unwrap()
            .into_parts();
        assert_eq!(started(outcome), (first, true));
        assert!(entries.is_empty(), "a duplicate appends nothing");
    }
    assert_ne!(other_key_holder, first);
    let before = (s.runs.clone(), s.start_keys.clone());
    let refused = s
        .outcome(start_with("refund", Some(b"1"), Some("k-1")), &key(1))
        .unwrap_err();
    assert_eq!(
        (
            refused.kind(),
            refused.reason(),
            refused.message(),
            refused.hint()
        ),
        (
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
            "this key made a run of another function",
            Some("use another key"),
        )
    );
    assert_eq!((s.runs.clone(), s.start_keys.clone()), before);
    assert_eq!(s.drawn, drawn_after, "no run ID is drawn for a repeat");
    assert_eq!(s.runs.len(), 2);
}

/// A start checks every rule, then that the function exists, then the key.
#[test]
fn a_start_checks_its_rules_then_the_function_then_the_key() {
    let mut s = two_functions();
    s.outcome(start_with("charge", None, Some("k-1")), &key(1))
        .unwrap();
    let drawn = s.drawn;
    let long = vec![b'1'; MAX_DATA_BYTES + 1];
    let cases = [
        // A bad input or key before an unknown function.
        (start_with("nobody", Some(&long), None), ErrorKind::Invalid),
        (start_with("nobody", None, Some("")), ErrorKind::Invalid),
        // An unknown function before a key another function took.
        (start_with("nobody", None, Some("k-1")), ErrorKind::NotFound),
        // A bad input before a key another function took.
        (
            start_with("refund", Some(b"{"), Some("k-1")),
            ErrorKind::Invalid,
        ),
        // A bad input with a key this function took: the rules first, not the first run.
        (
            start_with("charge", Some(b"{"), Some("k-1")),
            ErrorKind::Invalid,
        ),
        (start_with("refund", None, Some("k-1")), ErrorKind::Conflict),
    ];
    for (cmd, kind) in cases {
        let refused = s.outcome(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(refused.kind(), kind, "{cmd:?}");
    }
    assert_eq!(s.drawn, drawn);
    assert_eq!(s.runs.len(), 1);
}

/// A run input follows event data's rules at 524,288 bytes, and a key is 1 to 256 bytes with no
/// NUL; each refusal says what it is about and names its limit, and none says "event data".
#[test]
fn the_edges_of_a_run_input_and_a_start_key() {
    let mut s = two_functions();
    // A JSON string of exactly `n` bytes.
    let json = |n: usize| format!("\"{}\"", "a".repeat(n - 2)).into_bytes();
    let taken = [
        start_with("charge", Some(&json(MAX_DATA_BYTES)), None),
        start_with("charge", Some(b"{}"), None),
        start_with("charge", None, Some(&"k".repeat(MAX_IDEMPOTENCY_KEY_BYTES))),
        start_with("charge", None, Some("k")),
        start_with("charge", None, Some("ключ")),
        // Bytes, not characters: 128 two-byte characters fit.
        start_with("charge", None, Some(&"é".repeat(128))),
    ];
    for cmd in taken {
        s.outcome(cmd.clone(), &key(1))
            .unwrap_or_else(|r| panic!("{cmd:?}: {r:?}"));
    }
    let key_rule = "a start's idempotency key must be 1 to 256 bytes with no NUL";
    let refused = [
        (
            start_with("charge", Some(&json(MAX_DATA_BYTES + 1)), None),
            "run input exceeds 524288 bytes",
            "value_too_large",
        ),
        (
            start_with("charge", Some(br#"{"a": 1, "a": 2}"#), None),
            "run input is invalid: ",
            "json_duplicate_key",
        ),
        (
            start_with("charge", Some(b""), None),
            "run input is invalid: ",
            "invalid_json",
        ),
        (
            start_with("charge", None, Some("")),
            key_rule,
            "invalid_idempotency_key",
        ),
        (
            start_with(
                "charge",
                None,
                Some(&"k".repeat(MAX_IDEMPOTENCY_KEY_BYTES + 1)),
            ),
            key_rule,
            "invalid_idempotency_key",
        ),
        (
            start_with("charge", None, Some("k\0")),
            key_rule,
            "invalid_idempotency_key",
        ),
        (
            start_with("charge", None, Some(&format!("{}x", "é".repeat(128)))),
            key_rule,
            "invalid_idempotency_key",
        ),
    ];
    for (cmd, message, reason) in refused {
        let r = s.outcome(cmd.clone(), &key(1)).unwrap_err();
        assert_eq!(
            (r.kind(), r.reason()),
            (ErrorKind::Invalid, Some(reason)),
            "{cmd:?}"
        );
        // A JSON refusal goes on with what the value breaks; every other message is exact.
        if message.ends_with(": ") {
            assert!(
                r.message().len() > message.len(),
                "{cmd:?}: {}",
                r.message()
            );
            assert!(r.message().starts_with(message), "{cmd:?}: {}", r.message());
        } else {
            assert_eq!(r.message(), message, "{cmd:?}");
        }
        assert!(!r.message().contains("event"), "{}", r.message());
    }
}

/// A failed read of the start keys is the store's error, never a second run.
#[test]
fn a_failed_read_of_a_start_key_is_the_stores_error() {
    let mut s = two_functions();
    s.outcome(start_with("charge", None, Some("k-1")), &key(1))
        .unwrap();
    let view = Failing {
        store: &s,
        read: "started",
    };
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let cmd = start_with("charge", None, Some("k-1"));
    let decided = decide(&view, &cmd, &key(1), now(T), now(T), draws);
    assert_eq!(decided, Err(Error::Store("started failed".into())));
    // A key whose run the store lacks.
    s.runs.clear();
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let decided = decide(&s.tables, &cmd, &key(1), now(T), now(T), draws);
    assert!(matches!(decided, Err(Error::Store(_))), "{decided:?}");
}

/// A start whose last run sequence cannot be read returns the store's error.
#[test]
fn a_start_with_an_unreadable_run_sequence_is_the_stores_error() {
    let s = two_functions();
    let view = Failing {
        store: &s,
        read: "last_run_sequence",
    };
    let draws = Draws {
        run_ids: &mut std::iter::once("0190b5f0-0000-7000-8000-000000000123".parse().unwrap()),
        retry_jitter: &mut std::iter::empty(),
    };
    let decided = decide(&view, &start(), &key(1), now(T), now(T), draws);
    assert_eq!(
        decided,
        Err(Error::Store("last_run_sequence failed".into()))
    );
}

/// A start key reads back as it was written: kind 19, its key, then its run, whose ID must parse.
#[test]
fn a_start_key_is_kind_19() {
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    let entry = Entry::StartKey {
        key: "k-1".into(),
        run,
    };
    let mut bytes = Vec::new();
    encode(&entry.clone().into(), &mut bytes);
    let mut expected = vec![19];
    for field in [&b"k-1"[..], run.to_string().as_bytes()] {
        expected.extend_from_slice(&u32::try_from(field.len()).unwrap().to_le_bytes());
        expected.extend_from_slice(field);
    }
    assert_eq!(bytes, expected);
    assert_eq!(decode(&mut bytes.as_slice()), Some(entry.into()));
    // Its fields under the next kind, 20, which no entry is: none (Sol, step-5 check).
    let mut next = bytes.clone();
    next[0] = 20;
    assert_eq!(decode(&mut next.as_slice()), None, "kind 20");
    let last = bytes.len() - 1;
    bytes[last] = b'x';
    assert_eq!(
        decode(&mut bytes.as_slice()),
        None,
        "a run ID that does not parse"
    );
}

fn runs_page(s: &Store, filter: &RunFilter, limit: Option<u32>, cursor: Option<&str>) -> RunPage {
    let limit = limit.map(|l| std::num::NonZeroU32::new(l).unwrap());
    list_runs(&s.tables, token(1), filter, limit, cursor).unwrap()
}

fn sequences(page: &RunPage) -> Vec<u64> {
    page.runs.iter().map(|r| r.sequence).collect()
}

/// Runs 1 to 6: "charge" 1, 3 and 5, "refund" 2, 4 and 6; 1 and 2 created by one event, 3
/// completed.
fn listed_runs() -> Store {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &["x"])).unwrap();
    put_def(&mut s, named_fn("refund", &["x"])).unwrap();
    let event = stored_event(&mut s, 1, "x");
    s.trigger(&[event], &key(1)).unwrap();
    put_def(&mut s, named_fn("charge", &[])).unwrap();
    put_def(&mut s, named_fn("refund", &[])).unwrap();
    for f in ["charge", "refund", "charge", "refund"] {
        s.outcome(start_with(f, Some(b"{}"), None), &key(1))
            .unwrap();
    }
    // The claims take 1, which stays running, then 3, which completes.
    for _ in 0..2 {
        let Outcome::Claimed(Some(c)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
            panic!("a claim");
        };
        if c.lease.run == run_of(&s, 3) {
            s.outcome(complete(&c.lease.to_string(), 0), &key(1))
                .unwrap();
        }
    }
    s
}

fn run_of(s: &Store, sequence: u64) -> RunId {
    s.runs.values().find(|r| r.sequence == sequence).unwrap().id
}

/// Runs list newest first, by each filter alone and together, each as a list shows it.
#[test]
fn runs_list_newest_first_by_function_status_and_event() {
    let s = listed_runs();
    let event = Some(event_id(1).to_string());
    let filter = |function: Option<&str>, status, event_id: &Option<String>| RunFilter {
        function: function.map(str::to_owned),
        status,
        event_id: event_id.clone(),
        ..RunFilter::default()
    };
    let cases = [
        (filter(None, None, &None), vec![6, 5, 4, 3, 2, 1]),
        (filter(Some("charge"), None, &None), vec![5, 3, 1]),
        (filter(Some("nobody"), None, &None), vec![]),
        (filter(None, Some(Status::Completed), &None), vec![3]),
        (filter(None, Some(Status::Running), &None), vec![1]),
        (filter(None, Some(Status::Queued), &None), vec![6, 5, 4, 2]),
        (filter(None, None, &event), vec![2, 1]),
        (
            filter(Some("refund"), Some(Status::Queued), &event),
            vec![2],
        ),
        (filter(Some("charge"), Some(Status::Queued), &event), vec![]),
        (
            filter(Some("charge"), Some(Status::Running), &event),
            vec![1],
        ),
        (filter(None, None, &Some(event_id(2).to_string())), vec![]),
        (filter(None, None, &Some("not-an-id".into())), vec![]),
        (
            filter(Some("charge"), None, &Some("not-an-id".into())),
            vec![],
        ),
    ];
    for (f, expected) in cases {
        let page = runs_page(&s, &f, None, None);
        assert_eq!(sequences(&page), expected, "{f:?}");
        assert_eq!(page.next, None, "{f:?}");
        for listed in &page.runs {
            let run = s.runs.values().find(|r| r.id == listed.id).unwrap();
            assert_eq!(*listed, summary(run), "{f:?}");
        }
    }
    // A completed run is listed without its output, and a started one without its input.
    let completed = &runs_page(
        &s,
        &filter(None, Some(Status::Completed), &None),
        None,
        None,
    )
    .runs[0];
    assert_eq!(
        (completed.event, completed.status),
        (None, Status::Completed)
    );
    let triggered = &runs_page(&s, &filter(None, None, &event), None, None).runs[1];
    assert_eq!(triggered.event, Some(event_id(1)));
}

/// Runs list by the code label they are on now, alone and beside the other filters, newest first
/// and paged; a label no run has lists none, and one outside a label's rules is `Invalid` before
/// the store is read, as a put's is.
#[test]
fn runs_list_by_code_label() {
    let mut s = listed_runs();
    put_def(
        &mut s,
        Definition {
            code: "v2".into(),
            ..named_fn("charge", &[])
        },
    )
    .unwrap();
    for _ in 0..2 {
        s.outcome(start_with("charge", None, None), &key(1))
            .unwrap();
    }
    let on = |code: &str| RunFilter {
        code: Some(code.into()),
        ..RunFilter::default()
    };
    let cases = [
        (on("v1"), vec![6, 5, 4, 3, 2, 1]),
        (on("v2"), vec![8, 7]),
        (on("v3"), vec![]),
        (
            RunFilter {
                function: Some("refund".into()),
                ..on("v1")
            },
            vec![6, 4, 2],
        ),
        (
            RunFilter {
                function: Some("refund".into()),
                ..on("v2")
            },
            vec![],
        ),
        (
            RunFilter {
                status: Some(Status::Queued),
                ..on("v1")
            },
            vec![6, 5, 4, 2],
        ),
        (
            RunFilter {
                event_id: Some(event_id(1).to_string()),
                ..on("v1")
            },
            vec![2, 1],
        ),
        (
            RunFilter {
                event_id: Some(event_id(1).to_string()),
                ..on("v2")
            },
            vec![],
        ),
    ];
    for (f, expected) in cases {
        let page = runs_page(&s, &f, None, None);
        assert_eq!((sequences(&page), page.next), (expected, None), "{f:?}");
    }
    let first = runs_page(&s, &on("v1"), Some(4), None);
    assert_eq!(sequences(&first), [6, 5, 4, 3]);
    let second = runs_page(&s, &on("v1"), Some(4), first.next.as_deref());
    assert_eq!((sequences(&second), second.next), (vec![2, 1], None));
    let max = ironflowx_core::limits::MAX_FUNCTION_NAME_BYTES;
    let rule = format!("a code label is 1 to {max} bytes of letters, digits, '.', '_' and '-'");
    for code in [
        String::new(),
        "v 1".into(),
        "v@1".into(),
        "v".repeat(max + 1),
    ] {
        match list_runs(&s.tables, token(1), &on(&code), None, None) {
            Err(Error::Refused(r)) => assert_eq!(
                (r.kind(), r.message(), r.hint(), r.reason()),
                (ErrorKind::Invalid, rule.as_str(), None, None),
                "{code:?}"
            ),
            other => panic!("expected invalid for {code:?}, got {other:?}"),
        }
    }
    assert_eq!(
        sequences(&runs_page(&s, &on(&"v".repeat(max)), None, None)),
        [0u64; 0]
    );
}

/// Runs page by page, the last page, full or not, without a cursor; a cursor names the last run's
/// sequence, so runs created since are not listed on later pages.
#[test]
fn runs_list_page_by_page() {
    let mut s = listed_runs();
    let all = RunFilter::default();
    let empty = runs_page(&Store::default(), &all, None, None);
    assert_eq!((empty.runs.len(), empty.next), (0, None));
    let first = runs_page(&s, &all, Some(4), None);
    assert_eq!(sequences(&first), [6, 5, 4, 3]);
    assert_eq!(first.next, Some(format!("{}.3", token(1))));
    s.outcome(start_with("charge", None, None), &key(1))
        .unwrap();
    let second = runs_page(&s, &all, Some(4), first.next.as_deref());
    assert_eq!(
        (sequences(&second), second.next.clone()),
        (vec![2, 1], None)
    );
    let full = runs_page(&s, &all, Some(7), None);
    assert_eq!(
        (sequences(&full), full.next.clone()),
        (vec![7, 6, 5, 4, 3, 2, 1], None)
    );
    // A filter's pages hold its runs only.
    let charge = RunFilter {
        function: Some("charge".into()),
        ..RunFilter::default()
    };
    let first = runs_page(&s, &charge, Some(2), None);
    assert_eq!(sequences(&first), [7, 5]);
    let second = runs_page(&s, &charge, Some(2), first.next.as_deref());
    assert_eq!((sequences(&second), second.next), (vec![3, 1], None));
}

#[test]
fn the_run_page_limit_defaults_to_20_and_clamps_at_200() {
    let mut s = two_functions();
    for _ in 0..250 {
        s.outcome(start(), &key(1)).unwrap();
    }
    let all = RunFilter::default();
    assert_eq!(runs_page(&s, &all, None, None).runs.len(), 20);
    assert_eq!(runs_page(&s, &all, Some(200), None).runs.len(), 200);
    assert_eq!(runs_page(&s, &all, Some(201), None).runs.len(), 200);
    assert_eq!(runs_page(&s, &all, Some(1), None).runs.len(), 1);
}

/// A runs cursor that does not decode, or names another incarnation, is `Invalid`, before any
/// filter: an event ID that does not parse, or a code label outside a label's rules, does not hide
/// it.
#[test]
fn a_run_cursor_that_does_not_decode_or_names_another_incarnation_is_invalid() {
    let s = listed_runs();
    let all = RunFilter::default();
    let next = runs_page(&s, &all, Some(1), None).next.expect("more pages");
    let other = list_runs(
        &s.tables,
        token(2),
        &all,
        std::num::NonZeroU32::new(1),
        None,
    )
    .unwrap()
    .next
    .expect("more pages");
    let bad = [
        String::new(),
        format!("{}", token(1)),
        format!("{}.", token(1)),
        format!("{}.-1", token(1)),
        format!("{}.05", token(1)),
        format!("{}.charge", token(1)),
        format!("{}.18446744073709551616", token(1)),
        format!("+{next}"),
        other,
    ];
    let unparsed = RunFilter {
        event_id: Some("not-an-id".into()),
        ..RunFilter::default()
    };
    // Nor does a code label outside a label's rules.
    let bad_code = RunFilter {
        code: Some("v 1".into()),
        ..RunFilter::default()
    };
    for cursor in &bad {
        for filter in [&all, &unparsed, &bad_code] {
            match list_runs(&s.tables, token(1), filter, None, Some(cursor)) {
                Err(Error::Refused(r)) => assert_eq!(
                    (r.kind(), r.message(), r.hint(), r.reason()),
                    (ErrorKind::Invalid, "invalid cursor", None, None),
                    "{cursor:?} {filter:?}"
                ),
                other => panic!("expected invalid for {cursor:?}, got {other:?}"),
            }
        }
    }
    // A cursor past every sequence lists from the newest; one of 0 lists none.
    let past = format!("{}.{}", token(1), u64::MAX);
    assert_eq!(
        sequences(&runs_page(&s, &all, None, Some(&past))),
        [6, 5, 4, 3, 2, 1]
    );
    let zero = format!("{}.0", token(1));
    assert_eq!(runs_page(&s, &all, None, Some(&zero)).runs.len(), 0);
}

/// A failed read of a page of runs is the store's error, never an empty page.
#[test]
fn a_failed_read_of_a_run_page_is_the_stores_error() {
    let s = listed_runs();
    let view = Failing {
        store: &s,
        read: "runs_before",
    };
    let page = list_runs(&view, token(1), &RunFilter::default(), None, None);
    assert_eq!(page, Err(Error::Store("runs_before failed".into())));
}

#[test]
fn a_final_failure_without_a_code_is_a_recorded_step_outcome() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    let fail = Command::FailStep {
        lease: lease.clone(),
        position: 1,
        code: None,
        message: "payment refused".into(),
        final_failure: true,
        retry_after_seconds: None,
    };
    let error = RunError {
        code: None,
        message: "payment refused".into(),
        step: step_ref(1, "pay"),
    };
    let expected = Outcome::StepFailed {
        error: error.clone(),
    };
    assert_eq!(s.outcome(fail.clone(), &key(1)), Ok(expected.clone()));
    assert_eq!(
        s.step(the_run(&s).id, 1).unwrap().failures,
        1,
        "executor failure spends an attempt"
    );
    assert_eq!(the_run(&s).error, Some(error.clone()));
    for cmd in [fail, complete_step(&lease, 1, b"1")] {
        let (outcome, entries, events) = s.run_cmd(cmd, &key(1)).unwrap().into_parts();
        assert_eq!(outcome, expected);
        assert!(entries.is_empty() && events.is_empty());
    }
    let (outcome, entries, events) = s
        .run_cmd(begin(&lease, 1, "pay"), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!(outcome, Outcome::StepBegun(Begun::Failed { error }));
    assert!(entries.is_empty() && events.is_empty());
}

#[test]
fn only_the_exact_engine_prefix_is_reserved_for_step_failures() {
    for code in [
        "worker.error",
        "ironflowx",
        "other.ironflowx.x",
        "ironflowx.unknown_outcome",
    ] {
        let (mut s, lease) = claimed();
        let run = lease.run;
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
        let result = s.outcome(
            Command::FailStep {
                lease,
                position: 1,
                code: Some(code.into()),
                message: "payment refused".into(),
                final_failure: true,
                retry_after_seconds: None,
            },
            &key(1),
        );
        if code == "ironflowx.unknown_outcome" {
            let refusal = result.expect_err("client engine-prefixed code is refused");
            assert_eq!(refusal.kind(), ErrorKind::Invalid);
            assert_eq!(
                refusal.message(),
                "an executor's error code cannot start with ironflowx."
            );
            assert_eq!(s.step(run, 1).unwrap().failures, 0);
        } else {
            assert_eq!(
                result.expect("executor code is accepted"),
                Outcome::StepFailed {
                    error: RunError {
                        code: Some(code.into()),
                        message: "payment refused".into(),
                        step: step_ref(1, "pay"),
                    }
                }
            );
            assert_eq!(
                s.step(run, 1).unwrap().failures,
                1,
                "code {code} spends an attempt"
            );
        }
    }
}

#[test]
fn the_retry_uses_one_supplied_draw_and_replays_without_another() {
    for (first_delay_seconds, draw, delay) in [
        (None, 0, 900),
        (None, 32_768, 1_000),
        (None, u16::MAX, 1_099),
        (Some(301), 32_768, 301_000),
    ] {
        let (mut store, lease) = claimed();
        store
            .outcome(
                Command::PutFunction(Definition {
                    first_delay_seconds,
                    ..definition()
                }),
                &key(1),
            )
            .unwrap();
        let cmd = Command::FailRun {
            lease: lease.to_string(),
            failed_step: None,
            code: None,
            message: Some("later".into()),
            final_failure: None,
            retry_after_seconds: None,
        };
        let mut jitter = [draw].into_iter();
        let mut run_ids = std::iter::empty();
        let by = key(1);
        let time = now(T);
        let decide = |view: &Store,
                      run_ids: &mut std::iter::Empty<RunId>,
                      jitter: &mut std::array::IntoIter<u16, 1>| {
            decide(
                &view.tables,
                &cmd,
                &by,
                time,
                time,
                Draws {
                    run_ids,
                    retry_jitter: jitter,
                },
            )
            .unwrap()
            .into_parts()
        };
        let due_at = Timestamp::from_millis(T + delay);
        let (outcome, entries, events) = decide(&store, &mut run_ids, &mut jitter);
        assert_eq!(jitter.len(), 0);
        assert_eq!(outcome, Outcome::Retried { due_at });
        assert_eq!(
            entries,
            [Entry::RetryScheduled {
                run: lease.run,
                error: RunError {
                    code: None,
                    message: "later".into(),
                    step: None
                },
                due_at,
            }]
        );
        assert!(events.is_empty());
        fold(
            &mut store.tables,
            &[entries[0].clone().into()],
            time.timestamp(),
            &by,
        )
        .unwrap();
        assert_eq!(
            decide(&store, &mut run_ids, &mut jitter),
            (outcome, vec![], vec![])
        );
    }
}

#[test]
fn a_failure_report_checks_byte_limits_and_owned_codes_before_the_fence() {
    for (code, message, retry_after, expected) in [
        (Some("é".repeat(64)), "é".repeat(4_096), Some(86_400), None),
        (
            Some("é".repeat(64) + "a"),
            "m".into(),
            None,
            Some("an error code is 1 to 128 bytes with no NUL"),
        ),
        (
            Some(String::new()),
            "m".into(),
            None,
            Some("an error code is 1 to 128 bytes with no NUL"),
        ),
        (
            Some("e\0".into()),
            "m".into(),
            None,
            Some("an error code is 1 to 128 bytes with no NUL"),
        ),
        (
            Some("ironflowx.anything".into()),
            "m".into(),
            None,
            Some("an executor's error code cannot start with ironflowx."),
        ),
        (
            None,
            "é".repeat(4_096) + "a",
            None,
            Some("an error message is 1 to 8192 bytes with no NUL"),
        ),
        (
            None,
            String::new(),
            None,
            Some("an error message is 1 to 8192 bytes with no NUL"),
        ),
        (
            None,
            "m\0".into(),
            None,
            Some("an error message is 1 to 8192 bytes with no NUL"),
        ),
        (
            None,
            "m".into(),
            Some(86_401),
            Some("retry_after_seconds is 0 to 86400 seconds"),
        ),
    ] {
        let (mut s, lease) = claimed();
        let valid_lease = lease.to_string();
        s.outcome(begin(&valid_lease, 1, "pay"), &key(1)).unwrap();
        // A malformed report is Invalid even when its lease names no run.
        let lease = if expected.is_some() {
            "not a lease".into()
        } else {
            valid_lease
        };
        let cmd = Command::FailStep {
            lease: lease.clone(),
            position: 1,
            code: code.clone(),
            message: message.clone(),
            final_failure: true,
            retry_after_seconds: retry_after,
        };
        let body = Command::FailRun {
            lease,
            failed_step: None,
            code: code.clone(),
            message: Some(message.clone()),
            final_failure: Some(true),
            retry_after_seconds: retry_after,
        };
        if let Some(expected) = expected {
            for cmd in [cmd, body] {
                let before = the_run(&s);
                let refused = s.outcome(cmd, &key(1)).unwrap_err();
                assert_eq!(
                    (refused.kind(), refused.message()),
                    (ErrorKind::Invalid, expected)
                );
                assert_eq!(the_run(&s), before);
            }
        } else {
            let error = RunError {
                code: code.clone(),
                message: message.clone(),
                step: step_ref(1, "pay"),
            };
            assert_eq!(s.outcome(cmd, &key(1)), Ok(Outcome::StepFailed { error }));
            let error = RunError {
                code,
                message,
                step: None,
            };
            assert_eq!(
                s.outcome(body, &key(1)),
                Ok(Outcome::RunEnded(failed_end(&s, &error)))
            );
        }
    }
}

#[test]
fn a_queued_fail_run_answers_without_reading_the_named_step() {
    for queued_by in ["release", "step retry", "body retry"] {
        let (mut s, lease) = claimed();
        let run = lease.run;
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, 1, b"null"), &key(1))
            .unwrap();
        s.outcome(begin(&lease, 2, "pay"), &key(1)).unwrap();
        let step_report = Command::FailStep {
            lease: lease.clone(),
            position: 2,
            code: None,
            message: "later".into(),
            final_failure: false,
            retry_after_seconds: Some(2),
        };
        let body_report = Command::FailRun {
            lease: lease.clone(),
            failed_step: None,
            code: None,
            message: Some("later".into()),
            final_failure: None,
            retry_after_seconds: Some(2),
        };
        let named = Command::FailRun {
            lease: lease.clone(),
            failed_step: Some(2),
            code: None,
            message: None,
            final_failure: None,
            retry_after_seconds: None,
        };
        s.step_reads.set(0);
        let error = s.outcome(named.clone(), &key(1)).unwrap_err();
        assert_eq!(error.message(), "step 2 has no recorded failure");
        assert_eq!(s.step_reads.get(), 1, "running FailRun checks the step");
        let queued = match queued_by {
            "release" => release(&lease),
            "step retry" => step_report,
            "body retry" => body_report,
            _ => unreachable!(),
        };
        s.outcome(queued, &key(1))
            .expect("queue the run with its recorded target");
        if queued_by == "step retry" {
            assert_eq!(
                the_run(&s).retry,
                Some(ironflowx_execution::RetryTarget::Step(2))
            );
            assert_eq!(s.step(run, 2).unwrap().failures, 1);
        }
        s.step_reads.set(0);
        let result = s.outcome(named, &key(1));
        assert_eq!(
            s.step_reads.get(),
            0,
            "queued FailRun read a step ({queued_by})"
        );
        if queued_by == "body retry" {
            assert_eq!(
                result,
                Ok(Outcome::Retried {
                    due_at: Timestamp::from_millis(T + 2_000)
                })
            );
        } else {
            let refused = result.unwrap_err();
            assert_eq!(
                kind_and_hint(&refused),
                (ErrorKind::Conflict, Some("this execution is over"))
            );
        }
    }
}

#[test]
fn a_legacy_empty_failure_code_keeps_its_kind_and_bytes() {
    for kind in [10, 12, 13] {
        let mut bytes = vec![kind];
        field(&mut bytes, b"0190b5f0-0000-7000-8000-000000000001");
        if kind == 12 {
            bytes.extend_from_slice(&1_u32.to_le_bytes());
        }
        field(&mut bytes, b"");
        field(&mut bytes, b"m");
        if kind == 12 {
            bytes.push(1);
        }
        if kind != 10 {
            bytes.extend_from_slice(&1_u32.to_le_bytes());
            field(&mut bytes, b"s");
        }
        let mut input = bytes.as_slice();
        let legacy = decode(&mut input).unwrap();
        assert!(input.is_empty());
        let mut encoded = Vec::new();
        encode(&legacy, &mut encoded);
        assert_eq!(encoded, bytes);
    }
}

// ---- The journal (0.5) ----

/// A page of the run `id`'s journal, as this incarnation reads it.
fn journal_page<V: ExecutionView>(
    view: &V,
    id: &str,
    position: Option<u32>,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<JournalPage, Error<V::Error>> {
    let limit = limit.map(|l| std::num::NonZeroU32::new(l).unwrap());
    get_run_journal(view, token(1), id, position, limit, cursor)
}

/// Every page of the run's journal, or of one step's, followed by `next`, `limit` at a time.
fn whole_journal(s: &Store, position: Option<u32>, limit: u32) -> Vec<JournalEntry> {
    let id = the_run(s).id.to_string();
    let (mut entries, mut cursor) = (Vec::new(), None);
    loop {
        let page = journal_page(&s.tables, &id, position, Some(limit), cursor.as_deref()).unwrap();
        entries.extend(page.entries);
        match page.next {
            Some(next) => cursor = Some(next),
            None => return entries,
        }
    }
}

/// The run's whole journal. Read a page of one entry at a time, and by each step's position, it
/// is the same entry for entry: each page works out its first entry's execution and attempt from
/// the rows before it.
fn journal(s: &Store) -> Vec<JournalEntry> {
    let entries = whole_journal(s, None, 200);
    assert_eq!(whole_journal(s, None, 1), entries, "page by page");
    let positions: std::collections::BTreeSet<u32> = entries
        .iter()
        .filter_map(|e| match e.kind {
            JournalKind::StepBegan { position, .. }
            | JournalKind::StepCompleted { position, .. }
            | JournalKind::StepFailed { position, .. }
            | JournalKind::Carried { position, .. } => Some(position),
            _ => None,
        })
        .collect();
    for position in positions {
        let of_step: Vec<_> = entries
            .iter()
            .filter(|e| match e.kind {
                JournalKind::StepBegan { position: p, .. }
                | JournalKind::StepCompleted { position: p, .. }
                | JournalKind::StepFailed { position: p, .. }
                | JournalKind::Carried { position: p, .. } => p == position,
                _ => false,
            })
            .cloned()
            .collect();
        for limit in [1, 200] {
            assert_eq!(
                whole_journal(s, Some(position), limit),
                of_step,
                "step {position}, {limit} at a time"
            );
        }
    }
    entries
}

/// OPR-1: the run its journal replays to is the run as `get_run` reads it, but for the lease's
/// deadline after a renewal and the sequence, which no entry holds.
fn assert_replays(s: &Store) {
    let run = get_run(&s.tables, &the_run(s).id.to_string()).unwrap();
    let replayed = replay(run.id, journal(s)).expect("a journal begins with its creation");
    let mask = |r: Run| Run {
        lease_until: None,
        sequence: 0,
        ..r
    };
    assert_eq!(mask(replayed), mask(run));
}

fn fail_step(lease: &str, position: u32, code: &str, final_failure: bool) -> Command {
    Command::FailStep {
        lease: lease.to_owned(),
        position,
        code: Some(code.into()),
        message: format!("{code} failed"),
        final_failure,
        retry_after_seconds: None,
    }
}

fn fail_body(lease: &str, final_failure: bool) -> Command {
    Command::FailRun {
        lease: lease.to_owned(),
        failed_step: None,
        code: Some("bug".into()),
        message: Some("bug failed".into()),
        final_failure: Some(final_failure),
        retry_after_seconds: None,
    }
}

/// `by` claims "charge" once the run is due: the new lease.
fn claim_due(s: &mut Store, by: &Emitter) -> String {
    let run = the_run(s);
    if let Some(due) = run.due_at {
        s.time = s.time.max(due.as_millis());
    }
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), by).unwrap() else {
        panic!("the run is due");
    };
    claim.lease.to_string()
}

fn error(code: &str, step: Option<(u32, &str)>) -> RunError {
    RunError {
        code: Some(code.into()),
        message: format!("{code} failed"),
        step: step.and_then(|(p, n)| step_ref(p, n)),
    }
}

fn kinds(entries: &[JournalEntry]) -> Vec<JournalKind> {
    entries.iter().map(|e| e.kind.clone()).collect()
}

/// O1, OPR-1: every 0.4 entry kind, in commit order and numbered from 1, each with its record's
/// time and maker, the execution of the latest claim and a failure's attempt; the run it replays
/// to after every command is the run as it reads.
#[test]
fn a_journal_holds_every_change_of_a_run_in_order() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let id = the_run(&s).id;
    assert_replays(&s);
    let steps: Vec<(Command, u8)> = vec![
        (begin_with(&lease, 1, "reserve", false, Some(b"[ 1 ]")), 1),
        (complete_step(&lease, 1, br#"{"id":  7}"#), 1),
        (begin(&lease, 2, "pay"), 1),
        (fail_step(&lease, 2, "declined", false), 1),
    ];
    for (cmd, by) in steps {
        s.time += 1_000;
        s.outcome(cmd, &key(by)).unwrap();
        assert_replays(&s);
    }
    let retry_due = the_run(&s).due_at.unwrap();
    let second = claim_due(&mut s, &key(2));
    assert_replays(&s);
    let at_second = s.time;
    for cmd in [
        begin(&second, 2, "pay"),
        fail_step(&second, 2, "declined", true),
        fail_body(&second, false),
    ] {
        s.time += 1_000;
        s.outcome(cmd, &key(2)).unwrap();
        assert_replays(&s);
    }
    let body_due = the_run(&s).due_at.unwrap();
    let third = claim_due(&mut s, &key(1));
    s.time += 1_000;
    s.outcome(release(&third), &key(1)).unwrap();
    let released_at = s.time;
    assert_replays(&s);
    let fourth = claim_due(&mut s, &key(1));
    s.time += 1_000;
    s.outcome(complete(&fourth, 2), &key(1)).unwrap();
    assert_replays(&s);

    let entries = journal(&s);
    let numbers: Vec<u32> = entries.iter().map(|e| e.number).collect();
    assert_eq!(numbers, (1..=14).collect::<Vec<_>>(), "dense from 1");
    let at = |n: usize| entries[n - 1].at.as_millis();
    assert_eq!((at(1), at(2), at(3), at(7)), (T, T, T + 1_000, at_second));
    let by: Vec<Emitter> = entries.iter().map(|e| e.by.clone()).collect();
    let k = [key(1), key(2)];
    let want_by = [0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0].map(|i| k[i].clone());
    assert_eq!(by, want_by, "each entry's maker is its record's");
    let lease_until = |n: usize| match entries[n - 1].kind {
        JournalKind::Claimed { lease_until, .. } => lease_until,
        _ => panic!("entry {n} is a claim"),
    };
    let failure = error("declined", Some((2, "pay")));
    assert_eq!(
        kinds(&entries),
        [
            JournalKind::Created {
                function: "charge".into(),
                code: "v1".into(),
                origin: Origin::Input(b"null".to_vec()),
                deadline: None,
            },
            JournalKind::Claimed {
                execution: 1,
                lease_until: Timestamp::from_millis(T + 60_000),
                lost_leases: None,
            },
            JournalKind::StepBegan {
                execution: 1,
                position: 1,
                name: "reserve".into(),
                once: false,
                input: Some(b"[ 1 ]".to_vec()),
                sleep_until: None,
                deadline: None,
            },
            JournalKind::StepCompleted {
                execution: 1,
                position: 1,
                output: br#"{"id":  7}"#.to_vec(),
            },
            JournalKind::StepBegan {
                execution: 1,
                position: 2,
                name: "pay".into(),
                once: false,
                input: None,
                sleep_until: None,
                deadline: None,
            },
            JournalKind::StepFailed {
                execution: 1,
                position: 2,
                error: failure.clone(),
                attempt: 1,
                due_at: Some(retry_due),
            },
            JournalKind::Claimed {
                execution: 2,
                lease_until: lease_until(7),
                lost_leases: None,
            },
            JournalKind::StepBegan {
                execution: 2,
                position: 2,
                name: "pay".into(),
                once: false,
                input: None,
                sleep_until: None,
                deadline: None,
            },
            JournalKind::StepFailed {
                execution: 2,
                position: 2,
                error: failure,
                attempt: 2,
                due_at: None,
            },
            JournalKind::BodyFailed {
                execution: 2,
                error: error("bug", None),
                attempt: 1,
                due_at: body_due,
            },
            JournalKind::Claimed {
                execution: 3,
                lease_until: lease_until(11),
                lost_leases: None,
            },
            JournalKind::Released {
                execution: 3,
                due_at: Timestamp::from_millis(released_at),
            },
            JournalKind::Claimed {
                execution: 4,
                lease_until: lease_until(13),
                lost_leases: None,
            },
            JournalKind::Completed {
                execution: 4,
                output: b"null".to_vec(),
            },
        ]
    );
    assert_eq!(the_run(&s).id, id);
}

/// O2: a heartbeat, or a renewal by any accepted call, adds no entry; the replayed run differs
/// from the run only in its lease's deadline.
#[test]
fn a_renewal_is_no_journal_entry() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let before = journal(&s);
    for _ in 0..5 {
        s.time += 1_000;
        s.outcome(heartbeat(&[&lease]), &key(1)).unwrap();
    }
    assert_eq!(journal(&s), before);
    assert_eq!(
        the_run(&s).lease_until,
        Some(Timestamp::from_millis(s.time + 60_000))
    );
    assert_replays(&s);
}

/// A claim that took a running run holds the lost leases in a row, and the tenth lost lease's
/// failure holds them too; the replayed run counts them as the run does.
#[test]
fn a_lost_lease_is_on_the_claim_that_took_the_run_and_on_the_failure_it_caused() {
    let (mut s, _) = claimed();
    for n in 1..10 {
        s.time += 61_000;
        claim_due(&mut s, &key(2));
        let last = journal(&s).pop().unwrap().kind;
        assert_eq!(
            last,
            JournalKind::Claimed {
                execution: n + 1,
                lease_until: Timestamp::from_millis(s.time + 60_000),
                lost_leases: Some(n),
            }
        );
        assert_replays(&s);
    }
    s.time += 61_000;
    let empty = s.outcome(claim(&["charge@v1"]), &key(2)).unwrap();
    assert_eq!(empty, Outcome::Claimed(None));
    let last = journal(&s).pop().unwrap();
    assert_eq!(
        last.kind,
        JournalKind::Failed {
            execution: 10,
            error: the_run(&s).error.unwrap(),
            lost_leases: Some(10),
            body_failures: 0,
        }
    );
    assert_eq!(the_run(&s).lost_leases, 10);
    assert_replays(&s);
}

/// The failures replay tells apart: an executor's report ends a losing streak, even naming a step
/// the engine failed; the engine's step order failure keeps it.
#[test]
fn a_run_failed_after_a_lost_lease_replays_its_streak() {
    for report in [true, false] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        s.outcome(begin_with(&lease, 1, "pay", true, None), &key(1))
            .unwrap();
        s.time += 61_000;
        let second = claim_due(&mut s, &key(2));
        if report {
            // The engine fails the open `once` step, then the executor names it.
            s.outcome(begin_with(&second, 1, "pay", true, None), &key(2))
                .unwrap();
            let named = Command::FailRun {
                lease: second.clone(),
                failed_step: Some(1),
                code: None,
                message: None,
                final_failure: None,
                retry_after_seconds: None,
            };
            s.outcome(named, &key(2)).unwrap();
            let entries = journal(&s);
            let JournalKind::StepFailed { attempt, .. } = &entries[entries.len() - 2].kind else {
                panic!("the engine failed the step");
            };
            assert_eq!(*attempt, 1);
        } else {
            s.outcome(begin(&second, 1, "other"), &key(2)).unwrap();
        }
        assert_eq!(the_run(&s).status, Status::Failed);
        assert_eq!(the_run(&s).lost_leases, u32::from(!report));
        assert_replays(&s);
    }
}

/// A body's final failure counts against the body, and replays so.
#[test]
fn a_final_body_failure_ends_the_journal_and_counts() {
    let (mut s, lease) = claimed();
    s.outcome(fail_body(&lease.to_string(), true), &key(1))
        .unwrap();
    let last = journal(&s).pop().unwrap().kind;
    assert_eq!(
        last,
        JournalKind::Failed {
            execution: 1,
            error: error("bug", None),
            lost_leases: None,
            body_failures: 1,
        }
    );
    assert_eq!(the_run(&s).body_failures, 1);
    assert_replays(&s);
}

/// A run ID that does not parse, or names no run, is `NotFound`; a run nobody claimed has one
/// entry; the first page holds 20.
#[test]
fn a_journal_read_answers_not_found_and_its_first_page() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    for id in ["nope", "0190b5f0-0000-7000-8000-000000000999"] {
        let refused = journal_page(&s.tables, id, None, None, None).unwrap_err();
        let Error::Refused(r) = refused else {
            panic!("a refusal")
        };
        assert_eq!(r.kind(), ErrorKind::NotFound);
    }
    s.outcome(start_with("charge", Some(b"[ 7 ]"), None), &key(3))
        .unwrap();
    let entries = journal(&s);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (entries[0].number, &entries[0].by, &entries[0].kind),
        (
            1,
            &key(3),
            &JournalKind::Created {
                function: "charge".into(),
                code: "v1".into(),
                origin: Origin::Input(b"[ 7 ]".to_vec()),
                deadline: None,
            }
        )
    );
    let lease = claim_due(&mut s, &key(1));
    for i in 1..=12 {
        s.outcome(begin(&lease, i, "s"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, i, b"1"), &key(1)).unwrap();
    }
    let id = the_run(&s).id.to_string();
    let page = journal_page(&s.tables, &id, None, None, None).unwrap();
    assert_eq!(page.entries.len(), 20);
    assert_eq!(page.entries.last().unwrap().number, 20);
    assert_eq!(page.next, Some(format!("{}.{id}.20", token(1))));
}

/// OPR-1 over a mixed history: a 0.4 writer keeps a step failure's step in the log but not in
/// the step's row, so a later `FailRun` naming the step ends the run with an error that names
/// none, and counts no body failure. The journal replays to the run's count, not one the error
/// suggests.
#[test]
fn a_run_failed_for_a_step_whose_error_names_none_replays() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "declined", true), &key(1))
        .unwrap();
    let id = the_run(&s).id.to_string();
    let row = s.tables.steps.get_mut(&(id, 1)).unwrap();
    row.error.as_mut().unwrap().step = None;
    let fail = Command::FailRun {
        lease,
        failed_step: Some(1),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    s.outcome(fail, &key(1)).unwrap();
    assert_eq!(the_run(&s).body_failures, 0);
    let errors: Vec<_> = journal(&s)
        .into_iter()
        .filter_map(|e| match e.kind {
            JournalKind::StepFailed { error, .. } | JournalKind::Failed { error, .. } => {
                Some(error.step.map(|s| s.position))
            }
            _ => None,
        })
        .collect();
    assert_eq!(errors, [Some(1), None], "the log's step, the row's none");
    assert_replays(&s);
    // A run read that fails is the store's failure, not an unknown run.
    let read = journal_page(
        &Failing {
            store: &s,
            read: "run",
        },
        &the_run(&s).id.to_string(),
        None,
        None,
        None,
    );
    assert_eq!(read, Err(Error::Store("run failed".into())));
}

/// Entries whose run's row is gone are a store that lost it, not an unknown run.
#[test]
fn a_journal_without_its_run_is_the_stores_failure() {
    let (s, _) = claimed();
    let id = the_run(&s).id.to_string();
    let mut t = s.tables;
    t.runs.remove(&id);
    let read = journal_page(&t, &id, None, None, None);
    assert_eq!(read, Err(Error::Store(format!("run {id} is lost"))));
    t.journals.remove(&id);
    let Err(Error::Refused(r)) = journal_page(&t, &id, None, None, None) else {
        panic!("a refusal")
    };
    assert_eq!(r.kind(), ErrorKind::NotFound);
}

/// `replay` needs the creation first, and only once.
#[test]
fn replay_begins_with_the_creation() {
    let (s, _) = claimed();
    let entries = journal(&s);
    let id = the_run(&s).id;
    assert!(replay(id, entries[1..].to_vec()).is_none());
    let twice = [entries.clone(), entries].concat();
    assert!(replay(id, twice).is_none());
}

#[test]
fn fork_checks_its_step_range_before_looking_up_the_source() {
    let mut store = Store::default();
    for from_step in [0, 1002] {
        let refused = store
            .outcome(
                Command::Fork {
                    run_id: "missing".into(),
                    from_step,
                    code: None,
                    idempotency_key: None,
                },
                &key(1),
            )
            .unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Invalid);
        assert_eq!(refused.reason(), Some("from_step_out_of_range"));
        assert_eq!(refused.message(), "from_step must be between 1 and 1001");
    }
}

#[test]
fn a_fork_replays_a_carried_once_step_without_changing_the_source() {
    let (mut store, lease) = claimed();
    let source = lease.run;
    let original = lease.to_string();
    store
        .outcome(begin_with(&original, 1, "reserve", true, None), &key(1))
        .unwrap();
    let bytes = br#"{"id":  9007199254740993}"#;
    store
        .outcome(complete_step(&original, 1, bytes), &key(1))
        .unwrap();
    let before = store.run(source).unwrap().unwrap();
    let Outcome::RunStarted {
        run,
        duplicate: false,
    } = store
        .outcome(
            Command::Fork {
                run_id: source.to_string(),
                from_step: 2,
                code: Some("v2".into()),
                idempotency_key: None,
            },
            &key(2),
        )
        .unwrap()
    else {
        panic!("new fork")
    };
    assert_ne!(run, source);
    assert_eq!(store.run(source).unwrap(), Some(before));
    let fork = store.run(run).unwrap().unwrap();
    assert_eq!(
        (fork.steps, fork.execution, fork.created_by),
        (1, 0, key(2))
    );
    let Outcome::Claimed(Some(claimed)) = store.outcome(claim(&["charge@v2"]), &key(1)).unwrap()
    else {
        panic!("fork due at once")
    };
    let (answer, entries, events) = store
        .run_cmd(begin(&claimed.lease.to_string(), 1, "reserve"), &key(1))
        .unwrap()
        .into_parts();
    assert!(matches!(answer, Outcome::StepBegun(Begun::Completed { output }) if output == bytes));
    assert!(entries.is_empty() && events.is_empty());
}

/// A fork through the normal decision and fold, with the source left running on its own label.
fn fork_on(s: &mut Store, source: RunId, from_step: u32, code: &str) -> RunId {
    let reply = s
        .outcome(
            Command::Fork {
                run_id: source.to_string(),
                from_step,
                code: Some(code.into()),
                idempotency_key: None,
            },
            &key(2),
        )
        .unwrap();
    let Outcome::RunStarted {
        run,
        duplicate: false,
    } = reply
    else {
        panic!("new fork")
    };
    run
}

/// A fork of `source` from `from_step`, with `key` when given and the function's label.
fn fork_with(source: RunId, from_step: u32, key: Option<&str>) -> Command {
    fork_of(&source.to_string(), from_step, None, key)
}

fn fork_of(run_id: &str, from_step: u32, code: Option<&str>, key: Option<&str>) -> Command {
    Command::Fork {
        run_id: run_id.into(),
        from_step,
        code: code.map(str::to_owned),
        idempotency_key: key.map(str::to_owned),
    }
}

/// A claimed run of "charge" with step 1 recorded, and "refund" put beside it.
fn keyed_source() -> (Store, RunId) {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    put_def(&mut s, named_fn("refund", &[])).unwrap();
    let source = s.runs.values().next().unwrap().id;
    (s, source)
}

/// A keyed fork writes its run, then its key, in one decision, and the key is a start key: a
/// repeat answers the fork's run whatever its `from_step`, appending and drawing nothing, as does
/// a start of the same function; a start of another function is `Conflict` (D102, O10, O18).
#[test]
fn a_fork_key_is_a_start_key() {
    let (mut s, source) = keyed_source();
    let (outcome, entries, _) = s
        .run_cmd(fork_with(source, 2, Some("retry-1")), &key(2))
        .unwrap()
        .into_parts();
    let (fork, duplicate) = started(outcome);
    assert!(!duplicate);
    let [Entry::RunForked(forked), Entry::StartKey { key: k, run }] = entries.as_slice() else {
        panic!("the fork, then its key: {entries:?}");
    };
    assert_eq!((forked.run, k.as_str(), *run), (fork, "retry-1", fork));
    // Another run of the function: a key names a run of a function, not a source.
    let (other, _) = started(s.outcome(start(), &key(1)).unwrap());
    let drawn = s.drawn;
    let runs = s.runs.len();
    for cmd in [
        fork_with(source, 1, Some("retry-1")),
        fork_with(other, 1, Some("retry-1")),
        fork_of(&source.to_string(), 2, Some("v2"), Some("retry-1")),
        start_with("charge", Some(b"2"), Some("retry-1")),
    ] {
        let (outcome, entries, _) = s.run_cmd(cmd.clone(), &key(1)).unwrap().into_parts();
        assert_eq!(started(outcome), (fork, true), "{cmd:?}");
        assert!(entries.is_empty(), "a duplicate appends nothing: {cmd:?}");
    }
    let refused = s
        .outcome(start_with("refund", None, Some("retry-1")), &key(1))
        .unwrap_err();
    assert_eq!(
        (
            refused.kind(),
            refused.reason(),
            refused.message(),
            refused.hint()
        ),
        (
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
            "this key made a run of another function",
            Some("use another key"),
        )
    );
    assert_eq!((s.drawn, s.runs.len()), (drawn, runs));
}

/// A fork with a key a start took answers that start's run when it is of the source's function,
/// whatever the source, and is `Conflict` when it is of another; the fork appends nothing.
#[test]
fn a_fork_with_a_start_key_answers_its_run_or_is_refused() {
    let (mut s, source) = keyed_source();
    let (refund, _) = started(
        s.outcome(start_with("refund", None, Some("k-1")), &key(1))
            .unwrap(),
    );
    let (charge, _) = started(
        s.outcome(start_with("charge", None, Some("k-2")), &key(1))
            .unwrap(),
    );
    let drawn = s.drawn;
    let before = (s.runs.clone(), s.start_keys.clone());
    let refused = s
        .outcome(fork_with(source, 2, Some("k-1")), &key(2))
        .unwrap_err();
    assert_eq!(
        (
            refused.kind(),
            refused.reason(),
            refused.message(),
            refused.hint()
        ),
        (
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
            "this key made a run of another function",
            Some("use another key"),
        )
    );
    assert_ne!(refund, charge);
    // The started run is not the source: the key names the run, not a source.
    let (outcome, entries, _) = s
        .run_cmd(fork_with(source, 2, Some("k-2")), &key(2))
        .unwrap()
        .into_parts();
    assert_eq!(started(outcome), (charge, true));
    assert!(entries.is_empty());
    assert_eq!((s.runs.clone(), s.start_keys.clone()), before);
    assert_eq!(s.drawn, drawn);
}

/// A fork checks its rules, then the source, then its recorded steps, then the key: a repeat
/// whose `from_step` or key breaks a rule, or the source does not allow, is refused as such.
#[test]
fn a_fork_checks_its_rules_then_the_source_then_the_key() {
    let (mut s, source) = keyed_source();
    let first = fork_with(source, 2, Some("retry-2"));
    let (fork, _) = started(s.outcome(first, &key(2)).unwrap());
    s.outcome(start_with("refund", None, Some("k-1")), &key(1))
        .unwrap();
    let drawn = s.drawn;
    let runs = s.runs.len();
    let missing = "0190b5f0-0000-7000-8000-000000000999";
    let cases = [
        (
            fork_with(source, 1002, Some("retry-2")),
            ErrorKind::Invalid,
            Some("from_step_out_of_range"),
        ),
        (
            fork_with(source, 0, Some("k-1")),
            ErrorKind::Invalid,
            Some("from_step_out_of_range"),
        ),
        (
            fork_with(source, 3, Some("retry-2")),
            ErrorKind::Invalid,
            Some("steps_not_recorded"),
        ),
        (
            fork_with(source, 3, Some("k-1")),
            ErrorKind::Invalid,
            Some("steps_not_recorded"),
        ),
        (
            fork_of(&source.to_string(), 2, Some(""), Some("retry-2")),
            ErrorKind::Invalid,
            None,
        ),
        (
            fork_with(source, 2, Some("")),
            ErrorKind::Invalid,
            Some("invalid_idempotency_key"),
        ),
        (
            fork_of(missing, 2, None, Some("retry-2")),
            ErrorKind::NotFound,
            None,
        ),
        // The rules before the source: a bad key or step of a source that does not exist.
        (
            fork_of(missing, 2, None, Some("")),
            ErrorKind::Invalid,
            Some("invalid_idempotency_key"),
        ),
        (
            fork_of(missing, 1002, None, Some("retry-2")),
            ErrorKind::Invalid,
            Some("from_step_out_of_range"),
        ),
        (
            fork_with(source, 2, Some("k-1")),
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
        ),
    ];
    for (cmd, kind, reason) in cases {
        let refused = s.outcome(cmd.clone(), &key(2)).unwrap_err();
        assert_eq!(
            (refused.kind(), refused.reason()),
            (kind, reason),
            "{cmd:?}"
        );
    }
    assert_eq!((s.drawn, s.runs.len()), (drawn, runs));
    assert!(s.runs.contains_key(&fork.to_string()));
}

/// A fork's key follows a start key's rules: 1 to 256 bytes, no NUL.
#[test]
fn the_edges_of_a_fork_key() {
    let (mut s, source) = keyed_source();
    // Bytes, not characters: 128 two-byte characters fit.
    let taken = [
        "k".repeat(MAX_IDEMPOTENCY_KEY_BYTES),
        "k".into(),
        "é".repeat(128),
    ];
    for k in &taken {
        let (_, duplicate) = started(s.outcome(fork_with(source, 2, Some(k)), &key(2)).unwrap());
        assert!(!duplicate, "{k:?}");
    }
    let refused_keys = [
        "k".repeat(MAX_IDEMPOTENCY_KEY_BYTES + 1),
        String::new(),
        "a\0b".into(),
    ];
    for k in refused_keys {
        let refused = s
            .outcome(fork_with(source, 2, Some(&k)), &key(2))
            .unwrap_err();
        assert_eq!(
            (refused.kind(), refused.reason(), refused.message()),
            (
                ErrorKind::Invalid,
                Some("invalid_idempotency_key"),
                "a fork's idempotency key must be 1 to 256 bytes with no NUL"
            ),
            "{k:?}"
        );
    }
}

#[test]
fn forks_of_forks_return_generated_json_byte_for_byte() {
    let mut seed = 20261202_u64;
    for n in 0..64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let padding = " ".repeat((seed % 31) as usize);
        let output = format!(r#"[{padding}{seed}, {{"index":{n}}}, "☃"{padding}]"#);
        let (mut s, lease) = claimed();
        let run = lease.run;
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, 1, output.as_bytes()), &key(1))
            .unwrap();
        let b = fork_on(&mut s, run, 2, "v2");
        let c = fork_on(&mut s, b, 2, "v3");
        let Outcome::Claimed(Some(claimed)) = s.outcome(claim(&["charge@v3"]), &key(1)).unwrap()
        else {
            panic!("fork ready")
        };
        assert_eq!(claimed.lease.run, c);
        assert_eq!(s.recorded_origin(c, 1).unwrap(), Some(run));
        assert_eq!(
            s.outcome(begin(&claimed.lease.to_string(), 1, "reserve"), &key(1))
                .unwrap(),
            Outcome::StepBegun(Begun::Completed {
                output: output.into_bytes()
            })
        );
    }
}

#[test]
fn an_ordinary_journal_keeps_its_complete_first_page() {
    let (mut s, lease) = claimed();
    let run = lease.run;
    let lease = lease.to_string();
    let output = format!("{}0", " ".repeat(512 * 1024 - 1));
    for position in 1..=8 {
        s.outcome(begin(&lease, position, "pay"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, position, output.as_bytes()), &key(1))
            .unwrap();
    }
    let page = journal_page(&s.tables, &run.to_string(), None, None, None).unwrap();
    assert_eq!(
        numbers(&page),
        (1..=13).collect::<Vec<_>>(),
        "five outputs beside the input"
    );
    assert!(page.next.is_some());
    let rest = journal_page(
        &s.tables,
        &run.to_string(),
        None,
        None,
        page.next.as_deref(),
    )
    .unwrap();
    assert_eq!(
        numbers(&rest),
        (14..=18).collect::<Vec<_>>(),
        "the rest, no step lost"
    );
    assert_eq!(rest.next, None);
}

#[test]
fn a_full_fork_records_ranges_and_never_moves_a_steps_output() {
    let (mut s, lease) = claimed();
    let source = lease.run;
    // Seed the read tables so this test materializes each half-MiB outcome exactly once.
    let mut json = vec![b'a'; 512 * 1024];
    json[0] = b'"';
    *json.last_mut().unwrap() = b'"';
    for position in 1..=1000 {
        let step = Step {
            position,
            name: format!("step-{position}"),
            once: false,
            input: None,
            execution: 1,
            failures: 0,
            output: None,
            error: None,
            sleep_until: None,
            deadline: None,
        };
        s.tables.begin_step(source, &step).unwrap();
        s.tables.complete_step(source, position, &json).unwrap();
    }
    let reads = s.step_reads.get();
    let fork = fork_on(&mut s, source, 1001, "v2");
    assert_eq!(s.step_reads.get(), reads);
    assert_eq!(s.steps.len(), 1000, "only the original steps own outcomes");
    assert_eq!(s.carried.len(), 1000);
    let page = journal_page(&s.tables, &fork.to_string(), None, None, None).unwrap();
    // Creation has a nonempty input, so five half-MiB outcomes fit beside it, and six do not.
    assert_eq!(
        numbers(&page),
        [1, 2, 3, 4, 5, 6],
        "large fork journal exceeds its payload budget"
    );
    assert!(page.next.is_some(), "the carried steps after the page");
    let stored = s.log.last().unwrap().clone();
    let Entry::RunForked(record) = &stored else {
        panic!("fork record")
    };
    assert_eq!(
        record.origins,
        [ironflowx_execution::OriginRange {
            through: 1000,
            origin: source
        }]
    );
    let mut bytes = Vec::new();
    encode(&stored.clone().into(), &mut bytes);
    assert!(bytes.len() < 24 * 1024);
    assert_eq!(bytes[0], 21);
    assert_eq!(s.run(fork).unwrap().unwrap().steps, 1000);
    // A different originating run at every position is the largest legal range list, and the
    // longest names are the largest legal function and code.
    let mut worst = record.clone();
    worst.function = "f".repeat(MAX_FUNCTION_NAME_BYTES);
    worst.code = "c".repeat(MAX_FUNCTION_NAME_BYTES);
    worst.origins = (1..=1000)
        .map(|through| ironflowx_execution::OriginRange {
            through,
            origin: format!("0190b5f0-0000-7000-8001-{through:012}")
                .parse()
                .unwrap(),
        })
        .collect();
    let stored = Entry::RunForked(worst).into();
    bytes.clear();
    encode(&stored, &mut bytes);
    assert!(bytes.len() < 24 * 1024);
    let mut rest = bytes.as_slice();
    assert_eq!(decode(&mut rest), Some(stored));
    assert!(rest.is_empty());
    // A keyed fork's record also holds its key, at most 256 bytes.
    let key = Entry::StartKey {
        key: "k".repeat(MAX_IDEMPOTENCY_KEY_BYTES),
        run: fork,
    };
    encode(&key.into(), &mut bytes);
    // The record's envelope (token, ID, an emitter of at most 137 bytes, time, count) takes under
    // 300 bytes, so 1 KiB is left for it.
    assert!(bytes.len() < 23 * 1024, "{}", bytes.len());
}

#[test]
fn forks_preserve_a_queued_source_before_and_during_retry() {
    let (mut s, lease) = claimed();
    let req = Command::Release {
        lease: lease.to_string(),
    };
    s.outcome(req, &key(1)).unwrap();
    let before = s.run(lease.run).unwrap();
    fork_on(&mut s, lease.run, 1, "v2");
    assert_eq!(s.run(lease.run).unwrap(), before);
    let Outcome::Claimed(Some(reclaimed)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap()
    else {
        panic!("released source")
    };
    let retry = Command::FailRun {
        lease: reclaimed.lease.to_string(),
        failed_step: None,
        code: None,
        message: Some("retry".into()),
        final_failure: None,
        retry_after_seconds: Some(2),
    };
    s.outcome(retry, &key(1)).unwrap();
    let before = s.run(lease.run).unwrap().unwrap();
    assert_eq!(before.status, Status::Queued);
    fork_on(&mut s, lease.run, 1, "v3");
    assert_eq!(s.run(lease.run).unwrap(), Some(before));
}

#[test]
fn fork_validates_code_then_source_then_the_recorded_prefix() {
    let (mut s, lease) = claimed();
    s.outcome(begin(&lease.to_string(), 1, "open"), &key(1))
        .unwrap();
    for (id, code, kind, reason, hint) in [
        (
            "absent".to_string(),
            Some("bad label"),
            ErrorKind::Invalid,
            None,
            None,
        ),
        (
            "absent".to_string(),
            Some("v1"),
            ErrorKind::NotFound,
            None,
            None,
        ),
        (
            lease.run.to_string(),
            None,
            ErrorKind::Invalid,
            Some("steps_not_recorded"),
            Some("fork from step 1 or earlier"),
        ),
    ] {
        let before = s.log.len();
        let error = s
            .outcome(
                Command::Fork {
                    run_id: id,
                    from_step: 2,
                    code: code.map(str::to_owned),
                    idempotency_key: None,
                },
                &key(1),
            )
            .unwrap_err();
        assert_eq!(
            (error.kind(), error.reason(), error.hint()),
            (kind, reason, hint)
        );
        assert_eq!(s.log.len(), before);
    }
}

#[test]
fn fork_propagates_each_read_failure_before_drawing_an_id() {
    let (mut store, lease) = claimed();
    store
        .outcome(begin(&lease.to_string(), 1, "s"), &key(1))
        .unwrap();
    store
        .outcome(complete_step(&lease.to_string(), 1, b"1"), &key(1))
        .unwrap();
    let cmd = Command::Fork {
        run_id: lease.run.to_string(),
        from_step: 2,
        code: None,
        idempotency_key: Some("k".into()),
    };
    for read in [
        "run",
        "function",
        "recorded_origin",
        "started",
        "last_run_sequence",
    ] {
        let view = Failing {
            store: &store,
            read,
        };
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::empty(),
        };
        assert_eq!(
            decide(&view, &cmd, &key(1), now(T), now(T), draws),
            Err(Error::Store(format!("{read} failed")))
        );
    }
    store
        .tables
        .runs
        .get_mut(&lease.run.to_string())
        .unwrap()
        .sequence = u64::MAX;
    assert_eq!(
        store.outcome(cmd, &key(1)).unwrap_err().message(),
        "run sequences are used up"
    );
}

#[test]
fn malformed_fork_records_never_decode_as_a_different_fork() {
    let (mut s, lease) = claimed();
    let source = lease.run;
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "s"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    let child = fork_on(&mut s, source, 2, "v2");
    let mut bytes = Vec::new();
    encode(&s.log.last().unwrap().clone().into(), &mut bytes);
    for n in 0..bytes.len() {
        assert_eq!(decode(&mut &bytes[..n]), None, "truncated at {n}");
    }
    // Length-prefixed UTF-8 function and code follow kind, UUID and sequence.
    for offset in [1 + 16 + 8 + 4, 1 + 16 + 8 + 4 + "charge".len() + 4] {
        let mut bad = bytes.clone();
        bad[offset] = 0xff;
        assert_eq!(
            decode(&mut bad.as_slice()),
            None,
            "invalid text at {offset}"
        );
    }
    let mut bad = bytes.clone();
    let end = bad.len();
    bad[end - 16..].copy_from_slice(&child.to_bytes());
    assert_eq!(
        decode(&mut bad.as_slice()),
        None,
        "a child cannot own a carried outcome"
    );
    bad.copy_from_slice(&bytes);
    // A range end is strictly after the previous end and before the fork point.
    for through in [0_u32, 2, u32::MAX] {
        bad[end - 20..end - 16].copy_from_slice(&through.to_le_bytes());
        assert_eq!(decode(&mut bad.as_slice()), None);
    }
}

// ---- Relabel (O13, O14, O17) ----

fn relabel(run: RunId, code: &str, if_unheld: bool) -> Command {
    Command::Relabel {
        run: run.to_string(),
        code: code.to_owned(),
        if_unheld,
    }
}

/// What a call may change of the read store: its runs, steps and journal.
fn tables_of(s: &Store) -> impl PartialEq + std::fmt::Debug + use<> {
    (s.runs.clone(), s.steps.clone(), s.journals.clone())
}

/// OPR-8: a relabel of a running run queues it on the new label, due now, with no lost lease and
/// every count kept, and answers the run as it is after. Until the next claim, each call of the
/// execution it ended changes nothing of the read store: a step with an outcome still answers
/// it, and every other call, `ReleaseRun` among them, is over (O14). After a claim of the new
/// pair, which a claim of the old one cannot make, each is superseded.
#[test]
fn a_relabel_ends_a_running_execution_whose_calls_change_nothing() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "a"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"7"), &key(1)).unwrap();
    s.outcome(begin(&lease, 2, "b"), &key(1)).unwrap();
    s.time += 5_000;
    let before = the_run(&s);
    let decision = s.run_cmd(relabel(before.id, "v2", false), &key(3)).unwrap();
    let (outcome, entries, events) = decision.into_parts();
    let after = the_run(&s);
    assert_eq!(
        outcome,
        Outcome::Relabelled {
            run: the_run_read(&s),
            changed: true
        },
        "the answer is the run as GetRun reads it, its journal length with the relabel's entry"
    );
    assert_eq!(
        after,
        Run {
            code: "v2".into(),
            status: Status::Queued,
            due_at: Some(Timestamp::from_millis(s.time)),
            lease_until: None,
            relabelled: true,
            ..before.clone()
        }
    );
    assert_eq!(
        entries,
        [Entry::RunRelabelled {
            run: before.id,
            from: "v1".into(),
            to: "v2".into(),
            ended: true,
        }]
    );
    assert!(events.is_empty(), "a relabel emits nothing");
    let over = (ErrorKind::Conflict, Some("this execution is over"));
    let stop = "this execution was superseded: stop working on this run";
    let calls = [
        begin(&lease, 2, "b"),
        complete_step(&lease, 2, b"1"),
        fail_step(&lease, 2, "e", false),
        fail_body(&lease, false),
        complete(&lease, 2),
        release(&lease),
    ];
    s.time += 1_000;
    for (claimed_again, hint) in [(false, over.1.unwrap()), (true, stop)] {
        if claimed_again {
            assert_eq!(
                claim_10(&mut s, &key(2)),
                None,
                "the old pair takes nothing"
            );
            let cmd = claim(&["charge@v2"]);
            let Outcome::Claimed(Some(c)) = s.outcome(cmd, &key(2)).unwrap() else {
                panic!("the new pair takes the run");
            };
            assert_eq!(c.lease.execution, 2);
            assert!(!the_run(&s).relabelled, "the claim clears the mark");
        }
        for cmd in calls.clone() {
            let held = tables_of(&s);
            let r = s.run_cmd(cmd.clone(), &key(1)).unwrap_err();
            assert_eq!(
                kind_and_hint(&r),
                (ErrorKind::Conflict, Some(hint)),
                "{cmd:?}"
            );
            assert_eq!(tables_of(&s), held, "{cmd:?} changed the store");
        }
        let held = tables_of(&s);
        let renewed = s.outcome(heartbeat(&[&lease]), &key(1)).unwrap();
        let Outcome::Renewed(results) = renewed else {
            panic!("a heartbeat answers Renewed");
        };
        let [Err(r)] = results.as_slice() else {
            panic!("one refused lease: {results:?}");
        };
        assert_eq!(kind_and_hint(r), (ErrorKind::Conflict, Some(hint)));
        assert_eq!(tables_of(&s), held, "the heartbeat changed the store");
        // A repeated completion of a recorded step: its outcome before the claim, then refused.
        let held = tables_of(&s);
        let again = s.run_cmd(complete_step(&lease, 1, b"8"), &key(1));
        match claimed_again {
            false => assert_eq!(
                again.map(|d| d.into_parts()),
                Ok((
                    Outcome::StepCompleted {
                        output: b"7".to_vec()
                    },
                    Vec::new(),
                    Vec::new()
                ))
            ),
            true => assert_eq!(
                kind_and_hint(&again.unwrap_err()),
                (ErrorKind::Conflict, Some(stop))
            ),
        }
        assert_eq!(
            tables_of(&s),
            held,
            "the repeated completion changed the store"
        );
    }
}

/// A relabel of a queued run keeps its due time and retry, sets its lost leases to 0 and leaves
/// every attempt count: the new label's claim begins the failed step at its next attempt
/// (FRK-031, RUN-9).
#[test]
fn a_relabel_keeps_a_retry_and_every_attempt_count() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "e", false), &key(1))
        .unwrap();
    let queued = the_run(&s);
    let due = queued.due_at.unwrap();
    s.tables.runs.values_mut().next().unwrap().lost_leases = 4;
    let (outcome, entries, _) = s
        .run_cmd(relabel(queued.id, "v2", true), &key(3))
        .unwrap()
        .into_parts();
    let after = the_run(&s);
    assert_eq!(
        after,
        Run {
            code: "v2".into(),
            lost_leases: 0,
            ..queued.clone()
        },
        "the due time, the retry and the counts stand"
    );
    assert_eq!(
        outcome,
        Outcome::Relabelled {
            run: the_run_read(&s),
            changed: true
        }
    );
    assert!(matches!(
        entries.as_slice(),
        [Entry::RunRelabelled { ended: false, .. }]
    ));
    s.time = due.as_millis();
    let Outcome::Claimed(Some(c)) = s.outcome(claim(&["charge@v2"]), &key(2)).unwrap() else {
        panic!("due on the new label");
    };
    let lease = c.lease.to_string();
    let begun = s.outcome(begin(&lease, 1, "pay"), &key(2)).unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 2,
            timeout_at: None
        })
    );
}

/// A relabel is checked in its order, the first failure answering: the label's rules, the run
/// exists, it has not ended (whatever the label), it is not on that label already (a running
/// run goes on running, also with `if_unheld`), and only then whether an execution holds it.
#[test]
fn a_relabel_is_checked_in_its_order() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let id = the_run(&s).id;
    let lost: RunId = "0190b5f0-0000-7000-8000-00000000ffff".parse().unwrap();
    for (cmd, kind) in [
        (relabel(lost, "v 2", false), ErrorKind::Invalid),
        (relabel(id, "", false), ErrorKind::Invalid),
        (relabel(lost, "v2", false), ErrorKind::NotFound),
    ] {
        let r = s.run_cmd(cmd.clone(), &key(3)).unwrap_err();
        assert_eq!((r.kind(), r.reason()), (kind, None), "{cmd:?}");
    }
    let unparsed = Command::Relabel {
        run: "no ID".into(),
        code: "v2".into(),
        if_unheld: false,
    };
    let r = s.run_cmd(unparsed, &key(3)).unwrap_err();
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::NotFound, "run not found")
    );
    let view = Failing {
        store: &s,
        read: "run",
    };
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let decided = decide(
        &view,
        &relabel(id, "v2", false),
        &key(3),
        now(T),
        now(T),
        draws,
    );
    assert_eq!(decided, Err(Error::Store("run failed".into())));
    let held = tables_of(&s);
    for if_unheld in [false, true] {
        let (outcome, entries, _) = s
            .run_cmd(relabel(id, "v1", if_unheld), &key(3))
            .unwrap()
            .into_parts();
        let run = the_run(&s);
        assert_eq!(run.status, Status::Running);
        assert_eq!(
            (outcome, entries),
            (
                Outcome::Relabelled {
                    run: the_run_read(&s),
                    changed: false
                },
                Vec::new()
            )
        );
    }
    assert_eq!(tables_of(&s), held);
    let r = s.run_cmd(relabel(id, "v2", true), &key(3)).unwrap_err();
    assert_eq!(
        (r.kind(), r.reason(), r.hint()),
        (
            ErrorKind::Conflict,
            Some("run_held"),
            Some("an execution holds this run")
        )
    );
    s.outcome(complete(&lease, 0), &key(1)).unwrap();
    let held = tables_of(&s);
    for code in ["v2", "v1"] {
        let r = s.run_cmd(relabel(id, code, false), &key(3)).unwrap_err();
        assert_eq!(
            (r.kind(), r.reason(), r.hint()),
            (
                ErrorKind::Conflict,
                Some("run_ended"),
                Some("this run has ended: fork it")
            ),
            "to {code}"
        );
    }
    let r = s.run_cmd(relabel(id, "v 2", false), &key(3)).unwrap_err();
    assert_eq!(r.kind(), ErrorKind::Invalid, "the label before the run");
    assert_eq!(tables_of(&s), held, "an ended run is as it was");
}

/// OPR-13: with `if_unheld`, a relabel is refused while a claim may not take the run, by the
/// claim's own rule: a millisecond before its lease's deadline, and while the open's protection
/// holds past it; at the deadline it goes through and ends the execution. A claim or a renewal
/// decided first holds the run again.
#[test]
fn a_relabel_if_unheld_never_takes_a_run_a_claim_may_not() {
    let (mut s, _) = claimed();
    let id = the_run(&s).id;
    let lease = claim_10_again(&mut s);
    let deadline = the_run(&s).lease_until.unwrap().as_millis();
    let held = |s: &mut Store| {
        let r = s.run_cmd(relabel(id, "v2", true), &key(3)).unwrap_err();
        assert_eq!(
            (r.kind(), r.reason()),
            (ErrorKind::Conflict, Some("run_held"))
        );
    };
    s.time = deadline - 1;
    assert_eq!(claim_10(&mut s, &key(2)), None, "a claim may not take it");
    held(&mut s);
    // The open's protection: a ledger opened after the claim protects the lease past its deadline.
    s.time = deadline;
    s.opened = deadline - 9_999;
    assert_eq!(claim_10(&mut s, &key(2)), None, "protected by the open");
    held(&mut s);
    s.opened = deadline - 10_000;
    // A renewal decided first holds the run again.
    let renewed = s
        .outcome(heartbeat(&[&lease.to_string()]), &key(2))
        .unwrap();
    assert!(matches!(renewed, Outcome::Renewed(r) if r[0].is_ok()));
    held(&mut s);
    s.time = the_run(&s).lease_until.unwrap().as_millis();
    let (outcome, entries, _) = s
        .run_cmd(relabel(id, "v2", true), &key(3))
        .unwrap()
        .into_parts();
    assert!(matches!(outcome, Outcome::Relabelled { changed: true, .. }));
    assert!(matches!(
        entries.as_slice(),
        [Entry::RunRelabelled { ended: true, .. }]
    ));
    assert_eq!(
        journal(&s).last().unwrap().kind,
        JournalKind::Relabelled {
            from: "v1".into(),
            to: "v2".into(),
            execution: Some(lease.execution),
        }
    );
    // A queued run is held by no execution.
    s.time += 1;
    let (outcome, ..) = s
        .run_cmd(relabel(id, "v3", true), &key(3))
        .unwrap()
        .into_parts();
    assert!(matches!(outcome, Outcome::Relabelled { changed: true, .. }));
    // OPR-1: a queued run's relabel replays too.
    assert_replays(&s);
    let last = journal(&s).pop().unwrap();
    assert_eq!(
        last.kind,
        JournalKind::Relabelled {
            from: "v2".into(),
            to: "v3".into(),
            execution: None,
        }
    );
}

/// The store's one run, claimed again by key 2 under a 10-second lease once the first lapsed.
fn claim_10_again(s: &mut Store) -> Lease {
    s.time += 60_000;
    claim_10(s, &key(2)).expect("a lapsed lease is taken")
}

/// A failed read of a run's journal length is the store's error, for a read of the run and a
/// relabel alike; a relabel that would number its entry into the engine's reserve is refused
/// before it appends (D188), and one that changes nothing still answers at the last number.
#[test]
fn a_relabel_and_a_read_take_the_journal_length_from_the_store() {
    let (s, _) = claimed();
    let id = the_run(&s).id;
    let decide_with = |read, code| {
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::empty(),
        };
        let view = Failing { store: &s, read };
        decide(
            &view,
            &relabel(id, code, false),
            &key(3),
            now(T),
            now(T),
            draws,
        )
    };
    let failed = || Error::Store("journal_length failed".into());
    let view = Failing {
        store: &s,
        read: "journal_length",
    };
    assert_eq!(get_run(&view, &id.to_string()), Err(failed()));
    assert_eq!(decide_with("journal_length", "v2"), Err(failed()));
    let length = |decided: Result<Decision, Error<String>>| match decided.unwrap().into_parts() {
        (Outcome::Relabelled { run, changed }, entries, _) => {
            (run.journal_length, changed, entries.len())
        }
        other => panic!("{other:?}"),
    };
    // One short of the reserve, at its edge, and u32::MAX.
    let edge = u32::MAX - ENGINE_RESERVE;
    let (room, full) = (
        format!("journal_length={}", edge - 1),
        format!("journal_length={edge}"),
    );
    let (room, full, last) = (room.as_str(), full.as_str(), "journal_length=4294967295");
    assert_eq!(length(decide_with(room, "v2")), (edge, true, 1));
    assert_eq!(length(decide_with(last, "v1")), (u32::MAX, false, 0));
    // Into the reserve, and past the last journal number (#403).
    for read in [full, last] {
        assert_eq!(
            used_up(decide_with(read, "v2")),
            (ErrorKind::Invalid, "journal numbers are used up".to_owned()),
            "{read}"
        );
    }
}

/// A relabel sets the lost leases in a row to 0, so the new label's next lost lease is the first
/// (FRK-035).
#[test]
fn a_relabel_gives_the_new_label_a_fresh_run_of_lost_leases() {
    let (mut s, _) = lost(9);
    let id = the_run(&s).id;
    assert_eq!(the_run(&s).lost_leases, 9);
    s.time += 60_000;
    s.outcome(relabel(id, "v2", false), &key(3)).unwrap();
    assert_eq!(the_run(&s).lost_leases, 0);
    // OPR-1: the journal gives the reset streak and the mark, and the claim that clears it.
    assert_replays(&s);
    let Outcome::Claimed(Some(_)) = s.outcome(claim(&["charge@v2"]), &key(2)).unwrap() else {
        panic!("claimed on v2");
    };
    assert_replays(&s);
    s.time += 60_000;
    let Outcome::Claimed(Some(_)) = s.outcome(claim(&["charge@v2"]), &key(2)).unwrap() else {
        panic!("claimed again on v2");
    };
    let run = the_run(&s);
    assert_eq!((run.status, run.lost_leases), (Status::Running, 1));
}

/// Kind 22: the run, its labels before and after, and whether it ended an execution; a byte but 0
/// or 1 there is no entry.
#[test]
fn a_relabel_is_kind_22() {
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    for ended in [false, true] {
        let entry = Entry::RunRelabelled {
            run,
            from: "v1".into(),
            to: "v2-hotfix".into(),
            ended,
        };
        let mut expected = vec![22];
        for field in [run.to_string().as_bytes(), b"v1", b"v2-hotfix"] {
            expected.extend_from_slice(&u32::try_from(field.len()).unwrap().to_le_bytes());
            expected.extend_from_slice(field);
        }
        expected.push(u8::from(ended));
        let mut written = Vec::new();
        encode(&entry.clone().into(), &mut written);
        assert_eq!(written, expected);
        assert_eq!(decode(&mut written.as_slice()).expect("kind 22"), entry);
    }
    let mut bad = Vec::new();
    let entry = Entry::RunRelabelled {
        run,
        from: "v1".into(),
        to: "v2".into(),
        ended: true,
    };
    encode(&entry.into(), &mut bad);
    *bad.last_mut().unwrap() = 2;
    assert_eq!(decode(&mut bad.as_slice()), None);
    // A label that is not UTF-8, the one before or the new one, is no entry either.
    for at in ["v1", "v2"] {
        let mut bad = Vec::new();
        let entry = Entry::RunRelabelled {
            run,
            from: "v1".into(),
            to: "v2".into(),
            ended: true,
        };
        encode(&entry.into(), &mut bad);
        let label = bad.windows(2).position(|w| w == at.as_bytes()).unwrap();
        bad[label] = 0xFF;
        assert_eq!(decode(&mut bad.as_slice()), None, "{at}");
    }
    // A label one byte long: its length's first byte, 1, reads as a byte if the label is skipped.
    let mut whole = Vec::new();
    let entry = Entry::RunRelabelled {
        run,
        from: "v1".into(),
        to: "x".into(),
        ended: false,
    };
    encode(&entry.into(), &mut whole);
    for end in 1..whole.len() {
        assert_eq!(
            decode(&mut &whole[..end]),
            None,
            "{end} of {} bytes",
            whole.len()
        );
    }
}

// ---- Explain (O4, O6, O7, O16) ----

/// XPL-021, O4: a fork waits queued because it was forked, and every reason carries its source;
/// its source carries none, and its fork leaves it queued because of what queued it before.
#[test]
fn a_fork_says_where_it_came_from_whatever_its_reason() {
    let (mut s, lease) = claimed();
    let release = |lease: &Lease| Command::Release {
        lease: lease.to_string(),
    };
    s.outcome(release(&lease), &key(1)).unwrap();
    let fork = fork_on(&mut s, lease.run, 1, "v2").to_string();
    let source = Some(ForkSource {
        run_id: lease.run,
        step: 1,
    });
    let waiting = |s: &Store, id: &str| match explain_at(s, id, s.time) {
        Explanation {
            reason: Reason::WaitingForClaim { queued_because, .. },
            forked_from,
            ..
        } => (queued_because, forked_from),
        other => panic!("waiting: {other:?}"),
    };
    assert_eq!(waiting(&s, &fork), (QueuedBecause::Forked, source));
    assert_eq!(
        waiting(&s, &lease.run.to_string()),
        (QueuedBecause::Released, None)
    );
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v2"]), &key(1)).unwrap() else {
        panic!("the fork is claimed");
    };
    let leased = explain_at(&s, &fork, s.time);
    assert!(matches!(leased.reason, Reason::Leased { .. }), "{leased:?}");
    assert_eq!(leased.forked_from, source);
    s.outcome(release(&claim.lease), &key(1)).unwrap();
    assert_eq!(waiting(&s, &fork), (QueuedBecause::Released, source));
}

/// A run whose function the store lacks is a store that lost a row, not a run with no policy
/// and no label of its own: explaining it, waiting or in a retry delay, stops.
#[test]
fn a_lost_function_row_is_not_explained_as_defaults() {
    for retrying in [false, true] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        let cmd = if retrying {
            fail_body(&lease, false)
        } else {
            Command::Release { lease }
        };
        s.outcome(cmd, &key(1)).unwrap();
        s.tables.functions.clear();
        let id = the_run(&s).id.to_string();
        let explain = std::panic::AssertUnwindSafe(|| explain_at(&s, &id, s.time));
        let explained = std::panic::catch_unwind(explain);
        let panic = explained.expect_err("a lost function row");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        assert_eq!(
            message,
            Some("a run's function is stored"),
            "retrying {retrying}"
        );
    }
}

/// Explains the store's one run at the store's time and open, as the ledger's read does.
fn explained(s: &Store) -> Explanation {
    explain_at(s, &the_run(s).id.to_string(), s.time)
}

fn explain_at(s: &Store, id: &str, millis: i64) -> Explanation {
    match explain(&s.tables, id, now(millis), now(s.opened)) {
        Ok(e) => e,
        Err(e) => panic!("explain failed: {e:?}"),
    }
}

/// The one `next` a relabel suggestion is, to `code`, as XPL-003 and XPL-018 read it.
fn relabel_next(id: RunId, code: &str) -> Next {
    Next {
        operation: "RelabelRun",
        request: format!(r#"{{"run_id":"{id}","code":"{code}","if_unheld":true}}"#),
        scope: Scope::Write,
        effect: format!("moves the run to code label {code}, unless an execution holds it by then"),
    }
}

/// Decides `cmd` as key 1 at the store's clock, with every run's journal `length` entries long.
fn at_length(s: &Store, cmd: &Command, length: u32) -> Result<Decision, Error<String>> {
    let read = format!("journal_length={length}");
    let view = Failing {
        store: s,
        read: &read,
    };
    let draws = Draws {
        run_ids: &mut std::iter::repeat_with(|| {
            "0190b5f0-0000-7000-8000-000000000999".parse().unwrap()
        }),
        retry_jitter: &mut std::iter::repeat(32_768),
    };
    decide(&view, cmd, &key(1), now(s.time), now(s.opened), draws)
}

/// The refusal of a call with no room left in a journal it appends to.
fn used_up<T: std::fmt::Debug>(decided: Result<T, Error<String>>) -> (ErrorKind, String) {
    match decided {
        Err(Error::Refused(r)) => (r.kind(), r.message().to_owned()),
        other => panic!("refused, not {other:?}"),
    }
}

/// #404, D188: a caller's call leaves the engine's reserve of journal numbers in a run that stays
/// live, room for it to end through claims and fires alone. A call that ends the run, or a fork
/// of an ended one, completed or failed, needs no reserve; a keyed repeat of a fork appends
/// nothing, so it answers however full its source. Each call is taken with exactly the room it
/// needs, and refused one short; a fork counts its source's entry. A failed read of a journal's
/// length is the store's error.
#[test]
fn a_callers_call_leaves_the_engine_its_reserve() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let id = the_run(&s).id;
    let v2 = Definition {
        code: "v2".into(),
        ..definition()
    };
    s.outcome(Command::PutFunction(v2), &key(1)).unwrap();
    let (mut begun, _) = claimed();
    begun.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    let mut sleep = begin(&lease, 1, "nap");
    if let Command::BeginStep { sleep_seconds, .. } = &mut sleep {
        *sleep_seconds = Some(60);
    }
    let (forked, source) = keyed_source();
    let (mut ended, failed) = claimed();
    ended
        .outcome(fail_body(&failed.to_string(), true), &key(1))
        .unwrap();
    let (mut completed, done) = claimed();
    completed
        .outcome(complete(&done.to_string(), 0), &key(1))
        .unwrap();
    // The store, the call, the entries it journals on a run that exists, and whether that run
    // stays live.
    let calls = [
        (&s, begin(&lease, 1, "reserve"), 1, true),
        (&s, sleep, 2, true),
        (&begun, complete_step(&lease, 1, b"1"), 1, true),
        (&begun, fail_step(&lease, 1, "boom", false), 1, true),
        (&s, fail_body(&lease, false), 1, true),
        (&s, release(&lease), 1, true),
        (&s, relabel(id, "v2", false), 1, true),
        (&forked, fork_with(source, 1, None), 1, true),
        (&s, complete(&lease, 0), 1, false),
        (&s, fail_body(&lease, true), 1, false),
        (&ended, fork_with(the_run(&ended).id, 1, None), 1, false),
        (
            &completed,
            fork_with(the_run(&completed).id, 1, None),
            1,
            false,
        ),
    ];
    for (store, cmd, entries, live) in calls {
        let reserve = if live { ENGINE_RESERVE } else { 0 };
        let room = u32::MAX - reserve - entries;
        assert!(at_length(store, &cmd, room).is_ok(), "{cmd:?} at {room}");
        assert_eq!(
            used_up(at_length(store, &cmd, room + 1)),
            (ErrorKind::Invalid, "journal numbers are used up".to_owned()),
            "{cmd:?}"
        );
    }
    // A keyed repeat answers its run, appending nothing, however full its source.
    let (mut keyed, source) = keyed_source();
    let first = keyed
        .run_cmd(fork_with(source, 1, Some("k")), &key(2))
        .unwrap();
    let (fork, _) = started(first.into_parts().0);
    let repeat = at_length(&keyed, &fork_with(source, 1, Some("k")), u32::MAX);
    let (outcome, entries, _) = repeat.unwrap().into_parts();
    assert_eq!((started(outcome), entries.len()), ((fork, true), 0));
    let other = at_length(&keyed, &fork_with(source, 1, Some("j")), u32::MAX);
    assert_eq!(
        used_up(other),
        (ErrorKind::Invalid, "journal numbers are used up".to_owned())
    );
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let view = Failing {
        store: &s,
        read: "journal_length",
    };
    assert_eq!(
        decide(
            &view,
            &release(&lease),
            &key(1),
            now(s.time),
            now(s.opened),
            draws
        ),
        Err(Error::Store("journal_length failed".into()))
    );
}

/// "A value or list has one source": each line of the docs that states the engine's reserve
/// states [`ENGINE_RESERVE`], the one `a_run_at_the_reserves_edge_ends_through_claims_and_fires`
/// shows is exact.
#[test]
fn the_docs_state_the_engines_reserve() {
    let r = ENGINE_RESERVE;
    let architecture = include_str!("../../../docs/architecture.md");
    let decisions = include_str!("../../../docs/decisions.md");
    let changelog = include_str!("../../../CHANGELOG.md");
    let d188 = decisions
        .lines()
        .find(|l| l.starts_with("| D188 |"))
        .unwrap();
    let stated = [
        (
            architecture,
            format!("also leaves the last {r} numbers of a run to the engine"),
        ),
        (
            architecture,
            format!("would be numbered past `u32::MAX` − {r}."),
        ),
        (architecture, format!(" {r} is the most those take")),
        (d188, format!("leaves the last {r} journal numbers")),
        (d188, format!("would be numbered past `u32::MAX` − {r}.")),
        (d188, format!("The {r} is `max_lost_leases` + 3")),
        (d188, format!("costs a caller {r} of 4 billion numbers")),
        (
            changelog,
            format!("leaves the last {r} numbers of a run that stays live"),
        ),
    ];
    for (doc, line) in stated {
        assert!(doc.contains(&line), "{line}");
    }
}

/// The highest value `taken` takes, from `low`, which it takes, below `refused`, which it does not:
/// each range of the rules is one span, so bisection finds where it ends.
fn highest(low: u32, refused: u32, taken: impl Fn(u32) -> bool) -> u32 {
    assert!(
        taken(low) && !taken(refused),
        "{low} taken, {refused} refused"
    );
    let (mut low, mut refused) = (low, refused);
    while refused - low > 1 {
        let mid = low + (refused - low) / 2;
        if taken(mid) {
            low = mid;
        } else {
            refused = mid;
        }
    }
    low
}

/// `n` as the docs write a number: a comma between each three digits.
fn commas(n: impl TryInto<u64, Error: std::fmt::Debug>) -> String {
    let digits = n.try_into().unwrap().to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The comment above the line of the block that opens with `open` that holds `field`, its lines
/// joined by spaces: `//` in a `.proto`, `///` in Rust. The block ends at its closing brace.
fn comment_above(source: &str, open: &str, field: &str) -> String {
    let block = source
        .split(open)
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .unwrap_or_else(|| panic!("{open}"));
    let lines: Vec<&str> = block.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|l| !l.starts_with("//") && l.contains(field))
        .unwrap_or_else(|| panic!("{open} {field}"));
    let mut comment: Vec<&str> = lines[..at]
        .iter()
        .rev()
        .take_while(|l| l.starts_with("//"))
        .map(|l| l.trim_start_matches('/').trim())
        .collect();
    comment.reverse();
    comment.join(" ")
}

/// Whether `text` holds `phrase` as a whole: not inside a longer number, as `11 to` holds `1 to`
/// and `20,000` holds `20,`.
fn states(text: &str, phrase: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    let number = |c: Option<char>| c.is_some_and(|c| digit(c) || c == ',');
    // A phrase that ends in a number, or in a number and its comma, ends before any digit.
    let open = phrase.trim_end_matches(',').ends_with(digit);
    text.match_indices(phrase).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + phrase.len()..]);
        let starts = !(phrase.starts_with(digit) && number(before.chars().last()));
        let ends = !(open && after.trim_start_matches(',').starts_with(digit));
        starts && ends
    })
}

/// Each retry's delay in milliseconds, failing the body of a run of `d` until a failure is final,
/// each with the jitter draw `draw`: the middle of its range, 32,768, leaves a delay as the policy
/// sets it.
fn retry_delays(d: Definition, draw: u16) -> Vec<i64> {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, d).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let mut delays = Vec::new();
    loop {
        let lease = claim_due(&mut s, &key(1));
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::once(draw),
        };
        let failure = fail_body(&lease, false);
        let decision = decide(
            &s.tables,
            &failure,
            &key(1),
            now(s.time),
            now(s.opened),
            draws,
        );
        match decision.unwrap().into_parts().0 {
            Outcome::Retried { due_at } => delays.push(due_at.as_millis() - s.time),
            Outcome::RunEnded(_) => return delays,
            other => panic!("a failure answered {other:?}"),
        }
        s.outcome(failure, &key(1)).unwrap();
    }
}

/// #416: "A value or list has one source". Each range and default the execution rules decide,
/// found by what they take, each limit of `ironflowx_core::limits` a client meets, and the event
/// names `ironflowx_events::check_name` refuses as the engine's, is what the protos' comments, the
/// Rust types' docs and the protocol page state: a client written from those does not read
/// `architecture.md`. A claim's default wait is the engine's, not the rules'.
#[test]
fn the_protos_and_the_protocol_page_state_what_the_rules_take() {
    use ironflowx_core::limits::{
        MAX_BATCH_BYTES, MAX_BATCH_EVENTS, MAX_ERROR_CODE_BYTES, MAX_ERROR_MESSAGE_BYTES,
        MAX_EVENT_NAME_BYTES, MAX_KEY_LABEL_BYTES, MAX_METADATA_BYTES, MAX_STEP_INPUT_BYTES,
        MAX_STEP_NAME_BYTES, MAX_STEPS,
    };
    fn put(set: fn(&mut Definition, u32)) -> impl Fn(u32) -> bool {
        move |v| {
            let mut d = definition();
            set(&mut d, v);
            put_def(&mut Store::default(), d).is_ok()
        }
    }
    fn begun(cmd: fn(&str, u32) -> Command) -> impl Fn(u32) -> bool {
        move |v| {
            let (mut s, lease) = claimed();
            s.outcome(cmd(&lease.to_string(), v), &key(1)).is_ok()
        }
    }
    fn decided(cmd: fn(u32) -> Command) -> impl Fn(u32) -> bool {
        move |v| {
            let mut s = Store::default();
            put_def(&mut s, definition()).unwrap();
            s.outcome(cmd(v), &key(1)).is_ok()
        }
    }

    // The function's policy and timeouts.
    let policy = [
        put(|d, v| d.max_attempts = Some(v)),
        put(|d, v| d.first_delay_seconds = Some(v)),
        put(|d, v| d.max_delay_seconds = Some(v)),
    ];
    assert!(
        policy.iter().all(|taken| !taken(0)),
        "a policy field is 1 or more"
    );
    let [attempts, first, longest] = policy.map(|taken| highest(1, u32::MAX, taken));
    let both = |first, longest| {
        let d = Definition {
            first_delay_seconds: Some(first),
            max_delay_seconds: Some(longest),
            ..definition()
        };
        put_def(&mut Store::default(), d).is_ok()
    };
    assert!(
        both(2, 2) && !both(2, 1),
        "not below the first delay when both are put"
    );
    let timeouts = [
        put(|d, v| d.run_timeout_seconds = Some(v)),
        put(|d, v| d.step_timeout_seconds = Some(v)),
    ];
    let own_taken = begun(|lease, v| begin_timed(lease, Some(v)));
    assert!(
        timeouts.iter().all(|taken| taken(0)) && own_taken(0),
        "0 is no timeout"
    );
    let [run, step] = timeouts.map(|taken| highest(1, u32::MAX, taken));
    let own = highest(1, u32::MAX, own_taken);

    // The retry: its defaults, its doubling and its jitter.
    let tried = u32::try_from(retry_delays(definition(), 32_768).len()).unwrap() + 1;
    let delays = retry_delays(
        Definition {
            max_attempts: Some(attempts),
            ..definition()
        },
        32_768,
    );
    let (default_first, default_longest) =
        (delays[0] / 1_000, delays.iter().max().unwrap() / 1_000);
    for pair in delays.windows(2) {
        assert_eq!(
            pair[1],
            (pair[0] * 2).min(default_longest * 1_000),
            "doubling up to the longest: {delays:?}"
        );
    }
    let over = u32::try_from(default_longest).unwrap() + 1;
    let past = retry_delays(
        Definition {
            max_attempts: Some(3),
            first_delay_seconds: Some(over),
            ..definition()
        },
        32_768,
    );
    assert_eq!(
        past,
        [i64::from(over) * 1_000; 2],
        "the first delay, if longer, is the longest"
    );
    let jittered = |draw| {
        let d = Definition {
            max_attempts: Some(2),
            first_delay_seconds: Some(first),
            ..definition()
        };
        retry_delays(d, draw)[0]
    };
    let first_millis = i64::from(first) * 1_000;
    // The lowest draw shortens a delay by the part; draws as far either side of the middle move
    // it as far each way.
    let shorter = first_millis - jittered(0);
    assert!(shorter > 0, "the lowest draw shortens a delay");
    assert_eq!(
        first_millis - jittered(16_384),
        jittered(49_152) - first_millis,
        "a draw lengthens a delay as far as its mirror shortens it"
    );
    assert_eq!(first_millis % shorter, 0, "{shorter}");
    let part = match first_millis / shorter {
        10 => "a tenth",
        other => panic!("give or take 1/{other}"),
    };

    // A claim, a step, a report, a heartbeat, a sleep and a fork.
    fn claiming(pairs: u32, lease_seconds: Option<u32>, wait_seconds: Option<u32>) -> Command {
        Command::Claim {
            functions: (0..pairs).map(|i| format!("f{i}@v1")).collect(),
            lease_seconds,
            wait_seconds,
        }
    }
    let pairs_taken = decided(|n| claiming(n, None, None));
    assert!(!pairs_taken(0), "a claim names a pair or more");
    let pairs = highest(1, 1_000, pairs_taken);
    let lease_taken = decided(|v| claiming(1, Some(v), None));
    let shortest = (0..=ironflowx_execution::MAX_LEASE_SECONDS)
        .find(|&v| lease_taken(v))
        .expect("a lease length is taken");
    let longest_lease = highest(shortest, u32::MAX, lease_taken);
    let wait = highest(0, u32::MAX, decided(|v| claiming(1, None, Some(v))));
    let held = the_run(&claimed().0).lease_until.unwrap();
    let default_lease = (held.as_millis() - T) / 1_000;
    let leases_taken = decided(|n| {
        let leases: Vec<String> = (0..n)
            .map(|i| format!("0190b5f0-0000-7000-8000-{i:012}.1"))
            .collect();
        heartbeat(&leases.iter().map(String::as_str).collect::<Vec<_>>())
    });
    assert!(!leases_taken(0), "a heartbeat names a lease or more");
    let leases = highest(1, 1_000, leases_taken);
    // The event names the engine owns: each root and what is under it, in exact case.
    let roots = ironflowx_events::OWNED_ROOTS;
    for root in roots {
        let owned = [root.to_owned(), format!("{root}.x")];
        let free = [format!("{root}x"), root.to_uppercase()];
        assert!(
            owned
                .iter()
                .all(|n| ironflowx_events::check_name(n).is_err())
                && free.iter().all(|n| ironflowx_events::check_name(n).is_ok()),
            "{root} is owned, with the names under it, in exact case"
        );
    }
    let nap_taken = begun(|lease, v| sleep(lease, 1, "nap", v));
    assert!(!nap_taken(0), "a sleep is 1 second or more");
    let nap = highest(1, u32::MAX, nap_taken);
    let retry_after = highest(
        0,
        u32::MAX,
        begun(|lease, v| Command::FailRun {
            lease: lease.to_owned(),
            failed_step: None,
            code: None,
            message: Some("later".into()),
            final_failure: None,
            retry_after_seconds: Some(v),
        }),
    );
    let fork_taken = |from_step| {
        let refused = claimed()
            .0
            .outcome(
                Command::Fork {
                    run_id: "missing".into(),
                    from_step,
                    code: None,
                    idempotency_key: None,
                },
                &key(1),
            )
            .unwrap_err();
        refused.reason() != Some("from_step_out_of_range")
    };
    assert!(!fork_taken(0), "a fork is from step 1");
    let fork = highest(1, u32::MAX, fork_taken);

    // The edges of each value of JSON text: taken at a limit, refused one byte past it.
    fn edge(limit: usize, taken: &dyn Fn(&[u8]) -> bool) -> usize {
        let json = |n: usize| format!("\"{}\"", "x".repeat(n - 2)).into_bytes();
        let (at, past) = (taken(&json(limit)), taken(&json(limit + 1)));
        assert_eq!(
            (at, past),
            (true, false),
            "{limit} bytes taken, a byte more refused"
        );
        limit
    }
    fn in_run(calls: &dyn Fn(&str) -> Vec<Command>) -> bool {
        let (mut s, lease) = claimed();
        calls(&lease.to_string())
            .into_iter()
            .all(|c| s.outcome(c, &key(1)).is_ok())
    }
    let run_input = edge(MAX_DATA_BYTES, &|value| {
        let mut s = Store::default();
        put_def(&mut s, definition()).unwrap();
        s.outcome(start_with("charge", Some(value), None), &key(1))
            .is_ok()
    });
    let step_input = edge(MAX_STEP_INPUT_BYTES, &|value| {
        in_run(&|lease| vec![begin_with(lease, 1, "a", false, Some(value))])
    });
    let step_output = edge(MAX_DATA_BYTES, &|value| {
        in_run(&|lease| vec![begin(lease, 1, "a"), complete_step(lease, 1, value)])
    });
    let run_output = edge(MAX_DATA_BYTES, &|value| {
        in_run(&|lease| {
            vec![Command::Complete {
                lease: lease.to_owned(),
                steps: 0,
                output: Some(value.to_vec()),
            }]
        })
    });
    // A report's position: the first a step began at, so the first a report names.
    let complete_from = (0..=2)
        .find(|&v| in_run(&|lease| vec![begin(lease, 1, "a"), complete_step(lease, v, b"1")]))
        .expect("a report at the begun position is taken");
    let fail_from = (0..=2)
        .find(|&v| {
            in_run(&|lease| {
                vec![
                    begin(lease, 1, "a"),
                    Command::FailStep {
                        lease: lease.to_owned(),
                        position: v,
                        code: None,
                        message: "later".into(),
                        final_failure: false,
                        retry_after_seconds: None,
                    },
                ]
            })
        })
        .expect("a report at the begun position is taken");
    assert_eq!(
        (step, run),
        (own, nap),
        "the page gives both step timeouts one range, and a run timeout and a sleep one"
    );

    let days = |seconds: u32| {
        assert_eq!(seconds % 86_400, 0, "{seconds} is whole days");
        format!("{} ({} days)", commas(seconds), seconds / 86_400)
    };
    let [
        attempts,
        first,
        longest,
        step,
        own,
        retry_after,
        fork,
        wait,
        shortest,
    ] = [
        attempts,
        first,
        longest,
        step,
        own,
        retry_after,
        fork,
        wait,
        shortest,
    ]
    .map(commas);
    let [pairs, leases, longest_lease] = [pairs, leases, longest_lease].map(commas);
    let [default_first, default_longest, default_lease] =
        [default_first, default_longest, default_lease].map(commas);
    let second = if default_first == "1" {
        "second"
    } else {
        "seconds"
    };
    let [run_input, step_input, step_output, run_output] =
        [run_input, step_input, step_output, run_output].map(commas);
    let [
        message,
        code,
        steps,
        step_name,
        name,
        data,
        metadata,
        label,
        batch,
    ] = [
        MAX_ERROR_MESSAGE_BYTES,
        MAX_ERROR_CODE_BYTES,
        usize::try_from(MAX_STEPS).unwrap(),
        MAX_STEP_NAME_BYTES,
        MAX_EVENT_NAME_BYTES,
        MAX_DATA_BYTES,
        MAX_METADATA_BYTES,
        MAX_KEY_LABEL_BYTES,
        MAX_BATCH_EVENTS,
    ]
    .map(commas);
    assert_eq!(
        MAX_BATCH_BYTES % (1 << 20),
        0,
        "a batch's bytes are whole MiB"
    );
    let batch_mib = MAX_BATCH_BYTES >> 20;
    let key_bytes = commas(MAX_IDEMPOTENCY_KEY_BYTES);

    let proto = |file: &str| match file {
        "function" => {
            include_str!("../../../crates/ironflowx-proto/proto/ironflowx/v1/function.proto")
        }
        "execution" => {
            include_str!("../../../crates/ironflowx-proto/proto/ironflowx/v1/execution.proto")
        }
        "run" => include_str!("../../../crates/ironflowx-proto/proto/ironflowx/v1/run.proto"),
        "event" => include_str!("../../../crates/ironflowx-proto/proto/ironflowx/v1/event.proto"),
        "key" => include_str!("../../../crates/ironflowx-proto/proto/ironflowx/v1/key.proto"),
        _ => unreachable!(),
    };
    let field = |file: &str, message: &str, field: &str| {
        comment_above(
            proto(file),
            &format!("message {message} {{"),
            &format!(" {field} = "),
        )
    };
    let types = include_str!("../../../crates/ironflowx-proto/src/lib.rs");
    let rust = |type_: &str, field: &str| {
        comment_above(
            types,
            &format!("pub struct {type_} {{"),
            &format!("pub {field}:"),
        )
    };
    let page = include_str!("../../../docs/protocol.md");
    let architecture = include_str!("../../../docs/architecture.md");
    let row = |start: &str| {
        page.lines()
            .find(|l| l.starts_with(start))
            .unwrap_or_else(|| panic!("{start}"))
            .to_owned()
    };
    let jitter = format!("give or take {part}.");
    let whole = [
        (
            field("function", "PutFunctionRequest", "first_delay_seconds"),
            format!("1 to {first}. Absent: {default_first}."),
        ),
        (
            field("function", "PutFunctionRequest", "max_delay_seconds"),
            format!(
                "1 to {longest}, and not below first_delay_seconds when both are put. Absent: \
                 {default_longest}, or first_delay_seconds if longer."
            ),
        ),
        (
            rust("PutFunctionRequest", "first_delay_seconds"),
            format!("1 to {first}; `None`: {default_first}."),
        ),
        (
            rust("PutFunctionRequest", "max_delay_seconds"),
            format!(
                "1 to {longest}, and not below `first_delay_seconds` when both are put; `None`: \
                 {default_longest}, or `first_delay_seconds` if longer."
            ),
        ),
    ];
    for (text, expected) in whole {
        assert_eq!(text, expected);
    }
    let stated = [
        (
            field("function", "PutFunctionRequest", "max_attempts"),
            format!("{jitter} "),
        ),
        (
            field("function", "PutFunctionRequest", "max_attempts"),
            format!("1 to {attempts} attempts. Absent: {tried}."),
        ),
        (
            field("function", "PutFunctionRequest", "run_timeout_seconds"),
            format!(
                "in seconds, 1 to {}. 0 or absent: no run timeout.",
                days(run)
            ),
        ),
        (
            field("function", "PutFunctionRequest", "step_timeout_seconds"),
            format!(
                "in seconds, 1 to {step}, unless the begin asks for less. 0 or absent: no step \
                 timeout."
            ),
        ),
        (
            rust("PutFunctionRequest", "max_attempts"),
            format!("{jitter} "),
        ),
        (
            rust("PutFunctionRequest", "max_attempts"),
            format!("1 to {attempts} attempts; `None`: {tried}."),
        ),
        (
            rust("PutFunctionRequest", "run_timeout_seconds"),
            format!("1 to {}; `Some(0)` or `None`: none.", days(run)),
        ),
        (
            rust("PutFunctionRequest", "step_timeout_seconds"),
            format!("1 to {step}, unless the begin asks for less; `Some(0)` or `None`: none."),
        ),
        (
            field("execution", "ClaimRunRequest", "functions"),
            format!("1 to {pairs} different name@code pairs."),
        ),
        (
            field("execution", "ClaimRunRequest", "lease_seconds"),
            format!("{shortest} to {longest_lease}. Absent: {default_lease}."),
        ),
        (
            field("execution", "ClaimRunRequest", "wait_seconds"),
            format!("0 to {wait}."),
        ),
        (
            field("execution", "BeginStepRequest", "position"),
            format!("A begin past {steps} fails the run with ironflowx.too_many_steps."),
        ),
        (
            field("execution", "BeginStepRequest", "name"),
            format!("1 to {step_name} bytes,"),
        ),
        (
            field("execution", "BeginStepRequest", "input"),
            format!("JSON text, at most {step_input} bytes."),
        ),
        (
            field("execution", "BeginStepRequest", "sleep_seconds"),
            format!("Seconds after the begin, 1 to {}.", days(nap)),
        ),
        (
            field("execution", "BeginStepRequest", "timeout_seconds"),
            format!(
                "Seconds this begin may take, 1 to {own}, with the function's step timeout: the \
                 lower one applies. 0 or absent: none of its own."
            ),
        ),
        (
            rust("BeginStepRequest", "sleep_seconds"),
            format!("1 to {}:", days(nap)),
        ),
        (
            rust("BeginStepRequest", "timeout_seconds"),
            format!(
                "Seconds this begin may take, 1 to {own}, with the function's step timeout: the \
                 lower one applies. `Some(0)` or `None`: none of its own."
            ),
        ),
        (
            field("execution", "CompleteStepRequest", "position"),
            format!("From {complete_from}: the position the step's BeginStep named."),
        ),
        (
            field("execution", "FailStepRequest", "position"),
            format!("From {fail_from}: the position the step's BeginStep named."),
        ),
        (
            field("execution", "CompleteStepRequest", "output"),
            format!("JSON text, at most {step_output} bytes."),
        ),
        (
            field("execution", "CompleteRunRequest", "output"),
            format!("JSON text, at most {run_output} bytes."),
        ),
        (
            field("execution", "FailStepRequest", "code"),
            format!("1 to {code} bytes with no NUL;"),
        ),
        (
            field("execution", "FailStepRequest", "message"),
            format!("1 to {message} bytes with no NUL."),
        ),
        (
            field("execution", "FailStepRequest", "retry_after_seconds"),
            format!("0 to {retry_after} seconds;"),
        ),
        (
            field("execution", "HeartbeatRequest", "leases"),
            format!("1 to {leases} different leases."),
        ),
        (
            field("run", "StartRunRequest", "input"),
            format!("JSON text under event data's rules, at most {run_input} bytes."),
        ),
        (
            field("run", "ForkRunRequest", "from_step"),
            format!("1 to {fork}:"),
        ),
        (
            field("event", "EmitRequest", "name"),
            format!("1 to {name} bytes of UTF-8"),
        ),
        (
            field("event", "EmitRequest", "name"),
            format!(
                "in exact case: {}, and any name that starts with either and a '.'.",
                roots.join(", ")
            ),
        ),
        (
            architecture
                .lines()
                .find(|l| l.starts_with("| Name | Owned"))
                .unwrap()
                .to_owned(),
            format!(
                "in exact case: {} |",
                roots.map(|r| format!("`{r}`, `{r}.…`")).join(", ")
            ),
        ),
        (
            field("event", "EmitRequest", "data"),
            format!("At most {data} bytes as sent."),
        ),
        (
            field("event", "EmitRequest", "metadata"),
            format!("at most {metadata} bytes."),
        ),
        (
            field("event", "EmitRequest", "idempotency_key"),
            format!("1 to {key_bytes} bytes, no NUL."),
        ),
        (
            field("event", "EmitBatchRequest", "items"),
            format!("At most {batch}, else the whole batch is refused."),
        ),
        (
            field("event", "EmitBatchRequest", "items"),
            format!("total at most {batch_mib} MiB as sent,"),
        ),
        (
            field("key", "CreateKeyRequest", "label"),
            format!("At most {label} bytes,"),
        ),
        (
            row("- **Values.**"),
            format!("a run's input is at most {run_input} bytes,"),
        ),
        (
            row("- **Values.**"),
            format!(
                "A step timeout, a function's or a begin's, is 1 to {step} seconds; a run \
                 timeout and a sleep, 1 to {}.",
                days(run)
            ),
        ),
        (
            row("- **Values.**"),
            format!(
                "are {tried} attempts, a first delay of {default_first} {second} and a longest \
                 delay of {default_longest} seconds or the first delay if longer:"
            ),
        ),
        (row("- **Values.**"), format!(", {jitter} ")),
        (
            row("- **Name the pairs it runs.**"),
            format!("`ClaimRun` names 1–{pairs} different"),
        ),
        (
            row("- **Claim again when nothing came.**"),
            format!("`wait_seconds` (0–{wait},"),
        ),
        (
            row("- **Pick a lease length.**"),
            format!("`lease_seconds` is {shortest}–{longest_lease}, {default_lease} when absent:"),
        ),
        (
            row("- **Renew only its own leases.**"),
            format!("A heartbeat names 1–{leases} different leases"),
        ),
        (
            row("- **One step at a time.**"),
            format!("A run has at most {steps} steps."),
        ),
        (
            row("- **Send the step's input at most"),
            format!(
                "at most {step_input} bytes**, JSON text, and its output at most {step_output} ("
            ),
        ),
        (
            row("- **Complete the run**"),
            format!("its output at most {run_output} bytes."),
        ),
        (
            row("- **Fail the body**"),
            format!(
                "a `message` (1–{message} bytes), an optional `code` (1–{code} bytes, not \
                 starting `ironflowx.`), `final` and `retry_after_seconds` (0–{retry_after})"
            ),
        ),
    ];
    for (text, phrase) in stated {
        assert!(states(&text, &phrase), "{phrase}: {text}");
    }
}

/// "A value or list has one source": each line of the docs that states the journal numbers a fire
/// needs free states the fewest a fire takes a timeout with: a run's, a step's on its last
/// attempt, and one that would be retried, which needs as many (D188). The line that says how many
/// entries a retry appends states what the fire appends.
#[test]
fn the_docs_state_the_room_a_fire_needs() {
    let fewest = |s: &Store| {
        let length = s.journal_length(the_run(s).id).unwrap();
        (0..10u32)
            .find(|free| fire_at(s, u32::MAX - length - free).0 == 1)
            .expect("the timeout fires with 9 numbers free")
    };
    let mut overdue = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut overdue, timed(60)).unwrap();
    overdue.outcome(start(), &key(1)).unwrap();
    overdue.time += 60_000;
    let (mut last, _) = timed_step(30, Some(1));
    last.time += 30_000;
    let (mut retried, _) = timed_step(30, Some(2));
    retried.time += 30_000;
    let (run, step) = (fewest(&overdue), fewest(&last));
    assert_eq!(fewest(&retried), step, "a retry needs as many");
    let length = retried.journal_length(the_run(&retried).id).unwrap();
    let (_, appends, _) = fire_at(&retried, u32::MAX - length - step);

    let word = |n: u32| ["no", "one", "two", "three"][n as usize];
    let words = format!(
        "{} free journal number for a run timeout, {} for any step timeout, one that would be \
         retried included",
        word(run),
        word(step)
    );
    let entries = format!("its timeout's entries, {run} for a run's and {step} for a step's");
    let architecture = include_str!("../../../docs/architecture.md");
    let decisions = include_str!("../../../docs/decisions.md");
    let invariants = include_str!("../../../docs/invariants.md");
    let behaviors = include_str!("../../../docs/behaviors/README.md");
    let row = |doc: &'static str, start: &str| doc.lines().find(|l| l.starts_with(start)).unwrap();
    let stated = [
        (row(architecture, "**The timer driver**"), words.clone()),
        (row(invariants, "| TMR-2 |"), words.clone()),
        (row(behaviors, "| Every passed deadline"), words),
        (
            row(architecture, "**The engine's reserve**"),
            format!(
                "{run} entry for a run timeout and {step} for a step's, even one that would be \
                 retried, which appends {appends}:"
            ),
        ),
        (row(architecture, "| Full journal |"), entries.clone()),
        (row(decisions, "| D188 |"), entries),
    ];
    for (line, states) in stated {
        assert!(line.contains(&states), "{states}: {line}");
    }
}

/// #404, D188: a claim and a fire may take a journal to its last number. A claim one past it is
/// refused. A fire leaves out a timeout whose run's journal has no room for it, so it is neither
/// fired nor the next deadline: only a journal written before the reserve can be that full, and
/// refusing would stop every other run's timeout.
#[test]
fn a_claim_and_a_fire_take_the_reserve_to_the_last_number() {
    let mut queued = Store {
        time: T,
        ..Store::default()
    };
    queued
        .outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    queued.outcome(start(), &key(1)).unwrap();
    let room = u32::MAX - 1;
    let claim = claim(&["charge@v1"]);
    assert!(
        at_length(&queued, &claim, room).is_ok(),
        "a claim at {room}"
    );
    assert_eq!(
        used_up(at_length(&queued, &claim, room + 1)),
        (ErrorKind::Invalid, "journal numbers are used up".to_owned())
    );
    // Step 1's 30 s deadline has passed, on its one attempt.
    let (mut timed, _) = timed_step(30, Some(1));
    timed.time += 30_000;
    let run = the_run(&timed).id;
    let limit = ironflowx_execution::FireLimit::new(1).expect("a limit in range");
    let due = ironflowx_execution::due(&timed.tables, ms(timed.time), ms(timed.opened), limit);
    let [ironflowx_execution::Due::Step { effective, .. }] = due.unwrap()[..] else {
        panic!("the step is due");
    };
    let length = timed.journal_length(run).unwrap();
    let room = u32::MAX - 2 - length;
    assert_eq!(fire_at(&timed, room), (1, 2, None));
    assert_eq!(next_at(&timed, room), Some(effective));
    assert_eq!(fire_at(&timed, room + 1), (0, 0, None));
    assert_eq!(next_at(&timed, room + 1), None);
}

/// #404, D188: a fire judges each run's room by its own journal. Three runs past their run
/// timeouts take 1 entry each: all fire at their last number but one, none when full, and with
/// one full, wherever it is in the batch's order, the other two fire. A batch of 1 behind a full
/// run reads on past it: it fires the second, and the third is its next due. Before any has
/// passed, `next_due` names the second.
#[test]
fn a_fire_judges_each_runs_journal_by_itself() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, timed(60)).unwrap();
    let mut runs = Vec::new();
    for _ in 0..3 {
        s.outcome(start(), &key(1)).unwrap();
        let new = s.runs.values().find(|r| !runs.contains(&r.id)).unwrap();
        runs.push(new.id);
        s.time += 1_000;
    }
    s.time += 120_000;
    let length = s.journal_length(runs[0]).unwrap();
    let room = u32::MAX - 1 - length;
    assert_eq!(fire_at(&s, room), (3, 3, None));
    assert_eq!(fire_at(&s, room + 1), (0, 0, None));
    let failed = |entries: &[Entry]| -> Vec<RunId> {
        entries
            .iter()
            .map(|e| match e {
                Entry::RunFailed(f) => f.run(),
                other => panic!("{other:?}"),
            })
            .collect()
    };
    for full in runs.clone() {
        let read = format!("journal_full={full}");
        let (fired, entries, _) = fire_read(&s, &read, 10);
        let others: Vec<RunId> = runs.iter().copied().filter(|id| *id != full).collect();
        assert_eq!((fired, failed(&entries)), (2, others), "{full} full");
    }
    let read = format!("journal_full={}", runs[0]);
    let (fired, entries, next_due) = fire_read(&s, &read, 1);
    let third = s.runs[&runs[2].to_string()].deadline;
    assert_eq!(
        (fired, failed(&entries), next_due),
        (1, vec![runs[1]], third)
    );
    // Before any deadline has passed, the next due is the first a fire would take.
    let view = Failing {
        store: &s,
        read: &read,
    };
    let second = s.runs[&runs[1].to_string()].deadline;
    assert_eq!(
        ironflowx_execution::next_due(&view, ms(T), ms(s.opened)),
        Ok(second)
    );
}

/// #404, D188: a claim judges each run it appends to by its own journal. A claim that fails a
/// run for its tenth lost lease, then takes another, is refused when the run it takes is full.
#[test]
fn a_claim_judges_each_runs_journal_by_itself() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, definition()).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let lost = the_run(&s).id;
    // A claim, then one after each of 9 lost leases: the next lost lease is the tenth.
    for _ in 0..10 {
        claim_10(&mut s, &key(2)).expect("the run is claimed again");
        s.time += 20_000;
    }
    s.outcome(start(), &key(1)).unwrap();
    let taken = s
        .runs
        .values()
        .map(|r| r.id)
        .find(|id| *id != lost)
        .unwrap();
    s.time += 1_000;
    let claim_10 = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    let decide_with = |read: &str| {
        let view = Failing { store: &s, read };
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::repeat(32_768),
        };
        decide(&view, &claim_10, &key(2), now(s.time), now(s.opened), draws)
    };
    let (outcome, entries, _) = decide_with("").unwrap().into_parts();
    let Outcome::Claimed(Some(claim)) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(claim.lease.run, taken);
    assert!(
        matches!(entries.as_slice(), [.., Entry::RunFailed(f), Entry::Claimed { .. }] if f.run() == lost),
        "{entries:?}"
    );
    assert_eq!(
        used_up(decide_with(&format!("journal_full={taken}"))),
        (ErrorKind::Invalid, "journal numbers are used up".to_owned())
    );
}

/// #417, D188: a run whose journal is full blocks claims of its function and code label, and the
/// function's other runs move past it on a new one. The full run keeps its label, since it cannot
/// be relabelled; a claim of the new label takes the runs relabelled to it and started on it, and
/// one that still names the old label is refused.
#[test]
fn a_full_runs_function_goes_on_under_a_new_code_label() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, definition()).unwrap();
    let start_later = |s: &mut Store| {
        s.time += 1_000;
        started(s.outcome(start(), &key(1)).unwrap()).0
    };
    let (full, other) = (start_later(&mut s), start_later(&mut s));
    let read = format!("journal_full={full}");
    let blocked = (ErrorKind::Invalid, "journal numbers are used up".to_owned());
    let refused = |r: Result<Outcome, Refusal>| used_up(r.map_err(Error::Refused));
    assert_eq!(
        refused(s.run_read(&claim(&["charge@v1"]), &key(2), &read)),
        blocked
    );
    let moved_to = Definition {
        code: "v0".into(),
        ..definition()
    };
    put_def(&mut s, moved_to).unwrap();
    assert_eq!(
        refused(s.run_read(&relabel(full, "v0", true), &key(1), &read)),
        blocked
    );
    let moved = s.run_read(&relabel(other, "v0", true), &key(1), &read);
    assert!(
        matches!(&moved, Ok(Outcome::Relabelled { run, changed: true }) if run.id == other && run.code == "v0"),
        "{moved:?}"
    );
    let later = start_later(&mut s);
    // "v0" is named and sorts first, so only the due order puts the full run first.
    let both = claim(&["charge@v0", "charge@v1"]);
    assert_eq!(refused(s.run_read(&both, &key(2), &read)), blocked);
    for run in [other, later] {
        let taken = s.run_read(&claim(&["charge@v0"]), &key(2), &read);
        assert!(
            matches!(&taken, Ok(Outcome::Claimed(Some(c))) if c.lease.run == run && c.code == "v0"),
            "{taken:?}"
        );
    }
}

/// #417, D188: a fire judges room before its batch is applied. One that takes its run's last
/// numbers may name that run's own deadline as next due, which the next deadline, read afresh,
/// leaves out. A step timeout that would be retried needs the room a final one does, though it
/// appends less: a retry at the last number could not be claimed.
#[test]
fn a_fire_judges_room_before_its_batch_and_by_two_for_a_retry() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let d = Definition {
        run_timeout_seconds: Some(60),
        step_timeout_seconds: Some(30),
        max_attempts: Some(1),
        ..definition()
    };
    put_def(&mut s, d).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let Outcome::Claimed(Some(c)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    s.outcome(begin(&c.lease.to_string(), 1, "pay"), &key(1))
        .unwrap();
    s.time += 30_000;
    let room = u32::MAX - 2 - s.journal_length(c.lease.run).unwrap();
    let limit = ironflowx_execution::FireLimit::new(10).expect("a limit in range");
    assert_eq!(
        s.run_offset(&Command::Fire { limit }, &key(9), room),
        Ok(Outcome::Fired {
            fired: 1,
            next_due: Some(ms(T + 60_000)),
        })
    );
    // Read afresh, the run's own deadline needs the 1 number the fire did not leave.
    assert_eq!(next_at(&s, room - 1), Some(ms(T + 60_000)));
    assert_eq!(next_at(&s, room), None);

    let (mut retried, _) = timed_step(30, Some(2));
    retried.time += 30_000;
    let run = the_run(&retried).id;
    let room = u32::MAX - 2 - retried.journal_length(run).unwrap();
    let (fired, entries, next_due) = fire_read(&retried, &format!("journal_offset={room}"), 10);
    assert!(
        matches!((fired, entries.as_slice(), next_due), (1, [Entry::RetryScheduled { run: r, .. }], None) if *r == run),
        "{fired} {entries:?} {next_due:?}"
    );
    assert_eq!(fire_at(&retried, room + 1), (0, 0, None));
}

/// #404, D188: a fire reads on past step timeouts it has no room for. Three runs' step timeouts
/// are due, 2 entries each: with the first two full, a batch of 1 fires the third; with the first
/// full, it fires the second, and the third is its next due.
#[test]
fn a_fire_reads_past_step_timeouts_it_has_no_room_for() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let d = Definition {
        step_timeout_seconds: Some(30),
        max_attempts: Some(1),
        ..definition()
    };
    put_def(&mut s, d).unwrap();
    for _ in 0..3 {
        s.outcome(start(), &key(1)).unwrap();
        let Outcome::Claimed(Some(c)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
            panic!("a claim");
        };
        s.outcome(begin(&c.lease.to_string(), 1, "pay"), &key(1))
            .unwrap();
        s.time += 1_000;
    }
    s.time += 30_000;
    let limit = ironflowx_execution::FireLimit::new(3).expect("a limit in range");
    let due = ironflowx_execution::due(&s.tables, ms(s.time), ms(s.opened), limit).unwrap();
    let order: Vec<(RunId, Timestamp)> = due
        .iter()
        .map(|d| match *d {
            ironflowx_execution::Due::Step { run, effective, .. } => (run, effective),
            other => panic!("{other:?}"),
        })
        .collect();
    let [(first, _), (second, _), (third, effective)] = order[..] else {
        panic!("{order:?}");
    };
    let failed = |entries: &[Entry]| -> Vec<RunId> {
        entries
            .iter()
            .filter_map(|e| match e {
                Entry::StepFailed { run, .. } => Some(*run),
                _ => None,
            })
            .collect()
    };
    let (fired, entries, next_due) = fire_read(&s, &format!("journal_full={first},{second}"), 1);
    assert_eq!((fired, failed(&entries), next_due), (1, vec![third], None));
    let (fired, entries, next_due) = fire_read(&s, &format!("journal_full={first}"), 1);
    assert_eq!(
        (fired, failed(&entries), next_due),
        (1, vec![second], Some(effective))
    );
    let view = Failing {
        store: &s,
        read: &format!("journal_full={first},{second}"),
    };
    let next = ironflowx_execution::next_due(&view, ms(s.time), ms(s.opened));
    assert_eq!(next, Ok(Some(effective)));
}

/// #404, D188: a fire's and the next deadline's reads of the deadlines and of each due run's
/// journal length are the store's errors when they fail, for a run timeout and a step's.
#[test]
fn a_fires_room_reads_fail_as_the_store() {
    let mut runs = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut runs, timed(60)).unwrap();
    runs.outcome(start(), &key(1)).unwrap();
    runs.time += 120_000;
    let (mut steps, _) = timed_step(30, Some(1));
    steps.time += 30_000;
    for (store, kind) in [(&runs, "run"), (&steps, "step")] {
        for read in ["deadlines", "step_deadlines", "journal_length"] {
            let view = Failing { store, read };
            let draws = Draws {
                run_ids: &mut std::iter::empty(),
                retry_jitter: &mut std::iter::repeat(32_768),
            };
            let limit = ironflowx_execution::FireLimit::new(10).expect("a limit in range");
            let fire = Command::Fire { limit };
            let failed = Error::Store(format!("{read} failed"));
            let at = (now(store.time), now(store.opened));
            let decided = decide(&view, &fire, &key(9), at.0, at.1, draws);
            assert_eq!(decided.err(), Some(failed.clone()), "{kind} {read}");
            let next = ironflowx_execution::next_due(&view, ms(store.time), ms(store.opened));
            assert_eq!(next, Err(failed), "{kind} {read}");
        }
    }
}

/// Decides a fire at the store's clock with every journal `offset` entries longer than the
/// store's: how many it fired, the entries it appends, and its next due.
fn fire_at(s: &Store, offset: u32) -> (u32, usize, Option<Timestamp>) {
    let (fired, entries, next_due) = fire_read(s, &format!("journal_offset={offset}"), 10);
    (fired, entries.len(), next_due)
}

/// Decides a fire of at most `limit` at the store's clock through [`Failing`]'s `read`.
fn fire_read(s: &Store, read: &str, limit: u16) -> (u32, Vec<Entry>, Option<Timestamp>) {
    let view = Failing { store: s, read };
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::repeat(32_768),
    };
    let limit = ironflowx_execution::FireLimit::new(limit).expect("a limit in range");
    let fire = Command::Fire { limit };
    let decided = decide(&view, &fire, &key(9), now(s.time), now(s.opened), draws);
    match decided.unwrap().into_parts() {
        (Outcome::Fired { fired, next_due }, entries, _) => (fired, entries, next_due),
        other => panic!("{other:?}"),
    }
}

fn ms(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

/// The timer driver's next deadline, as [`fire_at`] reads the journals.
fn next_at(s: &Store, offset: u32) -> Option<Timestamp> {
    let read = format!("journal_offset={offset}");
    let view = Failing {
        store: s,
        read: &read,
    };
    ironflowx_execution::next_due(&view, ms(s.time), ms(s.opened)).unwrap()
}

impl Store {
    /// Decides `cmd` as `by` with every run's journal `offset` entries longer than the store's,
    /// and folds what it decided.
    fn run_offset(&mut self, cmd: &Command, by: &Emitter, offset: u32) -> Result<Outcome, Refusal> {
        self.run_read(cmd, by, &format!("journal_offset={offset}"))
    }

    /// Decides `cmd` as `by` through [`Failing`]'s `read`, and folds what it decided.
    fn run_read(&mut self, cmd: &Command, by: &Emitter, read: &str) -> Result<Outcome, Refusal> {
        let view = Failing { store: self, read };
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::repeat(32_768),
        };
        let decided = decide(&view, cmd, by, now(self.time), now(self.opened), draws);
        let (outcome, entries, _) = match decided {
            Ok(decision) => decision.into_parts(),
            Err(Error::Refused(r)) => return Err(r),
            Err(Error::Store(e)) => panic!("the store failed: {e}"),
        };
        let stored: Vec<Stored> = entries.iter().cloned().map(Stored::from).collect();
        let time = Timestamp::from_millis(self.time);
        fold(&mut self.tables, &stored, time, by).unwrap();
        Ok(outcome)
    }
}

/// #404, D188: the engine's reserve is exact. A run whose code took its journal as far as a
/// caller may, its last call a begin of a step that times out on its one attempt, still ends
/// through fires and claims alone: the step's timeout, then 10 lost leases to
/// `ironflowx.executor_lost`, its last entry at the last journal number.
#[test]
fn a_run_at_the_reserves_edge_ends_through_claims_and_fires() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let d = Definition {
        step_timeout_seconds: Some(30),
        max_attempts: Some(1),
        ..definition()
    };
    put_def(&mut s, d).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    let id = the_run(&s).id;
    let length = s.journal_length(id).unwrap();
    // The furthest a begin's one entry may take the journal: the longest offset it is taken at,
    // and folded there, searched a few reserves down so a regression fails at once.
    let begin = begin(&claim.lease.to_string(), 1, "pay");
    let top = u32::MAX - length - 1;
    let offset = (top - 4 * ENGINE_RESERVE..=top)
        .rev()
        .find(|offset| s.run_offset(&begin, &key(1), *offset).is_ok())
        .expect("a begin is taken");
    s.time += 30_000;
    let limit = ironflowx_execution::FireLimit::new(10).expect("a limit in range");
    s.run_offset(&Command::Fire { limit }, &key(9), offset)
        .expect("the step times out");
    let claim_10 = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    // A claim, then one after each lost lease, at most a few more than the 11 the end takes.
    for _ in 0..20 {
        if the_run(&s).status == Status::Failed {
            break;
        }
        s.run_offset(&claim_10, &key(2), offset)
            .expect("the engine has room");
        s.time += 60_000;
    }
    let error = the_run(&s).error.unwrap();
    assert_eq!(error.code.as_deref(), Some("ironflowx.executor_lost"));
    assert_eq!(s.journal_length(id).unwrap() + offset, u32::MAX);
}

/// OPR-5, D188: a relabel is offered only while the run's journal has room for its entry outside
/// the engine's reserve; one into the reserve is refused, so none is offered. So for a run
/// waiting for a claim and one whose lease lapsed, and a failed read of the length is the store's
/// error for both.
#[test]
fn a_relabel_is_offered_only_while_the_journal_has_room() {
    for lapsed in [false, true] {
        let (mut s, _) = claimed();
        let run = if lapsed {
            the_run(&s).id
        } else {
            s.time += 1_000;
            s.outcome(start(), &key(1)).unwrap();
            let queued = s.runs.values().find(|r| r.status == Status::Queued);
            queued.unwrap().id
        };
        let v2 = Definition {
            code: "v2".into(),
            ..definition()
        };
        s.outcome(Command::PutFunction(v2), &key(1)).unwrap();
        // Past the claim's 60 s lease, for the run it holds.
        let at = if lapsed { s.time + 120_000 } else { s.time };
        let explained = |read| {
            let view = Failing { store: &s, read };
            explain(&view, &run.to_string(), now(at), now(s.opened)).map(|e| e.next)
        };
        // One short of the reserve, then at its edge.
        let edge = u32::MAX - ENGINE_RESERVE;
        let (room, full) = (
            format!("journal_length={}", edge - 1),
            format!("journal_length={edge}"),
        );
        assert_eq!(
            explained(&room),
            Ok(vec![relabel_next(run, "v2")]),
            "lapsed: {lapsed}"
        );
        assert_eq!(explained(&full), Ok(vec![]), "lapsed: {lapsed}");
        assert_eq!(
            explained("journal_length"),
            Err(Error::Store("journal_length failed".into())),
            "lapsed: {lapsed}"
        );
    }
}

/// OPR-5, D188: a failed run's fork is offered while its journal has room for the fork's entry
/// on it, up to the last journal number, since an ended run needs no reserve; at the last one a
/// fork is refused, so none is offered, by `ExplainRun` or by a relabel's refusal. A failed read
/// of the length is the store's error.
#[test]
fn a_fork_is_offered_only_while_the_journal_has_room() {
    let (mut s, lease) = claimed();
    s.outcome(fail_body(&lease.to_string(), true), &key(1))
        .unwrap();
    let run = the_run(&s).id;
    let explained = |read| {
        let view = Failing { store: &s, read };
        let e = explain(&view, &run.to_string(), now(s.time), now(s.opened))?;
        Ok(e.next.iter().map(|n| n.operation).collect::<Vec<_>>())
    };
    // u32::MAX - 1, then u32::MAX.
    assert_eq!(explained("journal_length=4294967294"), Ok(vec!["ForkRun"]));
    assert_eq!(explained("journal_length=4294967295"), Ok(vec![]));
    assert_eq!(
        explained("journal_length"),
        Err(Error::Store("journal_length failed".into()))
    );
    let hint = |length| match at_length(&s, &relabel(run, "v2", false), length) {
        Err(Error::Refused(r)) => (r.reason(), r.hint().map(str::to_owned)),
        other => panic!("refused, not {other:?}"),
    };
    let ended = Some("run_ended");
    let fork = Some("this run has ended: fork it".to_owned());
    assert_eq!(hint(u32::MAX - 1), (ended, fork));
    assert_eq!(hint(u32::MAX), (ended, None));
    let view = Failing {
        store: &s,
        read: "journal_length",
    };
    let draws = Draws {
        run_ids: &mut std::iter::empty(),
        retry_jitter: &mut std::iter::empty(),
    };
    let relabelled = decide(
        &view,
        &relabel(run, "v2", false),
        &key(1),
        now(s.time),
        now(s.opened),
        draws,
    );
    assert_eq!(
        relabelled.err(),
        Some(Error::Store("journal_length failed".into()))
    );
}

/// XPL-001, XPL-002, XPL-003: a run nobody has claimed waits for a claim from its due time, and
/// says why it was queued, how many runs of its label an execution holds, and, when its function
/// is on another label now, offers a relabel there. Each count is of its own label: a lease
/// that lapsed counts no more.
#[test]
fn a_run_nobody_claimed_waits_for_a_claim() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.time += 1_000;
    s.outcome(start(), &key(1)).unwrap();
    let second = s
        .runs
        .values()
        .find(|r| r.status == Status::Queued)
        .unwrap()
        .clone();
    let at = |s: &Store| explain_at(s, &second.id.to_string(), s.time);
    let waiting = |leased_on_label, function_code: Option<&str>| Reason::WaitingForClaim {
        since: second.due_at.unwrap(),
        queued_because: QueuedBecause::Created,
        function_code: function_code.map(str::to_owned),
        leased_on_label,
    };
    assert_eq!(
        at(&s),
        Explanation {
            run: second.id,
            status: Status::Queued,
            code: "v1".into(),
            reason: waiting(1, None),
            forked_from: None,
            deadline: None,
            next: Vec::new(),
        },
        "the first run's lease is live on the label"
    );
    s.outcome(
        Command::PutFunction(Definition {
            code: "v2".into(),
            ..definition()
        }),
        &key(1),
    )
    .unwrap();
    let e = at(&s);
    assert_eq!(e.reason, waiting(1, Some("v2")));
    assert_eq!(e.next, [relabel_next(second.id, "v2")]);
    // The lease, 60 seconds, lapses.
    s.time += 60_000;
    assert_eq!(
        at(&s).reason,
        waiting(0, Some("v2")),
        "a lapsed lease is not held"
    );
    s.time -= 60_000;
    s.outcome(start(), &key(1)).unwrap();
    let third = s.runs.values().max_by_key(|r| r.sequence).unwrap().clone();
    let e = explain_at(&s, &third.id.to_string(), s.time);
    assert!(
        matches!(
            e.reason,
            Reason::WaitingForClaim {
                leased_on_label: 0,
                function_code: None,
                ..
            }
        ),
        "no run of v2 is held: {e:?}"
    );
    assert_eq!(e.next, []);
}

/// XPL-004, XPL-017, OPR-4: a run between attempts is in a retry delay until its due time, then
/// waits for a claim, queued because it was retried. A millisecond before the due time it is
/// still in the delay. A body's retry names no step. The most attempts are the function's. A
/// release before the failure makes it the second execution, and still the first attempt.
#[test]
fn a_run_between_attempts_is_in_a_retry_delay_until_due() {
    for body in [false, true] {
        let mut s = Store {
            time: T,
            ..Store::default()
        };
        let three = Definition {
            max_attempts: Some(3),
            ..definition()
        };
        s.outcome(Command::PutFunction(three), &key(1)).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let Outcome::Claimed(Some(first)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap()
        else {
            panic!("a claim");
        };
        s.outcome(release(&first.lease.to_string()), &key(1))
            .unwrap();
        let Outcome::Claimed(Some(second)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap()
        else {
            panic!("a second claim");
        };
        let lease = second.lease.to_string();
        s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
        let failed = if body {
            fail_body(&lease, false)
        } else {
            fail_step(&lease, 1, "declined", false)
        };
        s.outcome(failed, &key(1)).unwrap();
        let run = the_run(&s);
        let due = run.due_at.unwrap();
        let id = run.id.to_string();
        let code = if body { "bug" } else { "declined" };
        let step = (!body).then(|| StepRef {
            position: 1,
            name: "pay".into(),
        });
        let delay = Reason::RetryDelay {
            due_at: due,
            step: step.clone(),
            attempt: 1,
            max_attempts: 3,
            error: RunError {
                code: Some(code.into()),
                message: format!("{code} failed"),
                step: if body { None } else { step },
            },
        };
        let before = explain_at(&s, &id, due.as_millis() - 1);
        assert_eq!(
            (before.status, before.reason, before.next),
            (Status::Queued, delay, vec![])
        );
        let e = explain_at(&s, &id, due.as_millis());
        assert_eq!(
            e.reason,
            Reason::WaitingForClaim {
                since: due,
                queued_because: QueuedBecause::Retried,
                function_code: None,
                leased_on_label: 0,
            },
            "body {body}"
        );
        // Claimed when due and failed alike again: the second attempt.
        s.time = due.as_millis();
        let Outcome::Claimed(Some(third)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap()
        else {
            panic!("a claim when due");
        };
        let lease = third.lease.to_string();
        s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
        let failed = if body {
            fail_body(&lease, false)
        } else {
            fail_step(&lease, 1, "declined", false)
        };
        s.outcome(failed, &key(1)).unwrap();
        let again = the_run(&s).due_at.unwrap();
        let e = explain_at(&s, &id, again.as_millis() - 1);
        assert!(
            matches!(e.reason, Reason::RetryDelay { attempt: 2, .. }),
            "body {body}: {e:?}"
        );
    }
}

/// XPL-005, XPL-006, XPL-018, OPR-4, O16: a run an execution holds is leased until a claim may
/// take it, by the claim's own rule: a millisecond before its deadline it is leased, at it the
/// lease has lapsed; after a reopen, the open's time plus the lease's length holds it too. A
/// lapsed lease on an old label is offered a relabel.
#[test]
fn a_held_run_is_leased_until_a_claim_may_take_it() {
    let (mut s, lease) = claimed();
    s.outcome(begin(&lease.to_string(), 1, "pay"), &key(1))
        .unwrap();
    let run = the_run(&s);
    let id = run.id.to_string();
    let deadline = run.lease_until.unwrap();
    let step = Some(StepRef {
        position: 1,
        name: "pay".into(),
    });
    let leased = Reason::Leased {
        execution: 1,
        held_by: key(1),
        lease_until: deadline,
        step: step.clone(),
        step_deadline: None,
    };
    let lapsed = |claimable_at, function_code: Option<&str>| Reason::LeaseLapsed {
        lease_until: deadline,
        claimable_at,
        lost_leases: 0,
        max_lost_leases: 10,
        function_code: function_code.map(str::to_owned),
        leased_on_label: 0,
        step: step.clone(),
    };
    let e = explain_at(&s, &id, deadline.as_millis() - 1);
    assert_eq!(
        (e.status, &e.reason, &e.next),
        (Status::Running, &leased, &vec![])
    );
    assert_eq!(
        explain_at(&s, &id, deadline.as_millis()).reason,
        lapsed(deadline, None)
    );
    // A reopen a second before the deadline protects the lease for its length, 60 seconds.
    s.opened = deadline.as_millis() - 1_000;
    let protected = Timestamp::from_millis(s.opened + 60_000);
    assert_eq!(
        explain_at(&s, &id, protected.as_millis() - 1).reason,
        leased
    );
    assert_eq!(
        explain_at(&s, &id, protected.as_millis()).reason,
        lapsed(protected, None)
    );
    s.opened = 0;
    s.outcome(
        Command::PutFunction(Definition {
            code: "v2".into(),
            ..definition()
        }),
        &key(1),
    )
    .unwrap();
    let e = explain_at(&s, &id, deadline.as_millis());
    assert_eq!(e.reason, lapsed(deadline, Some("v2")));
    assert_eq!(e.next, [relabel_next(run.id, "v2")]);
    assert_eq!(
        explain_at(&s, &id, deadline.as_millis() - 1).next,
        [],
        "no relabel while a lease protects the run"
    );
    // A lapsed lease a claim took is lost: the next lapse counts one before it.
    s.time = deadline.as_millis();
    let Outcome::Claimed(Some(_)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim of the lapsed run");
    };
    let again = the_run(&s).lease_until.unwrap();
    let e = explain_at(&s, &id, again.as_millis());
    assert!(
        matches!(e.reason, Reason::LeaseLapsed { lost_leases: 1, .. }),
        "{e:?}"
    );
}

/// XPL-007 and XPL-008: an ended run says when it ended and by which execution; a failed one, its
/// error with its step, and the fork from that step. A completed run offers nothing.
#[test]
fn an_ended_run_says_when_and_how() {
    let (mut s, lease) = claimed();
    s.time += 1_000;
    s.outcome(complete(&lease.to_string(), 0), &key(1)).unwrap();
    let e = explained(&s);
    assert_eq!(
        (e.status, e.reason, e.next),
        (
            Status::Completed,
            Reason::Completed {
                ended_at: Timestamp::from_millis(s.time),
                execution: 1
            },
            vec![]
        )
    );
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "declined", true), &key(1))
        .unwrap();
    s.time += 1_000;
    let cmd = Command::FailRun {
        lease: lease.clone(),
        failed_step: Some(1),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    s.outcome(cmd, &key(1)).unwrap();
    let run = the_run(&s);
    let e = explained(&s);
    let fork = Next {
        operation: "ForkRun",
        request: format!(r#"{{"run_id":"{}","from_step":1}}"#, run.id),
        scope: Scope::Write,
        effect: "makes a new run from step 1, on the function's code label, with this run's input"
            .into(),
    };
    assert_eq!(
        run.error.as_ref().unwrap().step,
        step_ref(1, "pay"),
        "its error's step"
    );
    assert_eq!(
        (e.status, e.reason, e.next),
        (
            Status::Failed,
            Reason::Failed {
                ended_at: Timestamp::from_millis(s.time),
                error: run.error.clone().unwrap(),
                execution: 1,
            },
            vec![fork]
        )
    );
}

/// The one next of the store's failed run: `ForkRun` from `from_step`, its request exactly the run
/// and that step, needing `write`, and its effect, which names a `once` step it begins again.
/// Sent as it stands, it starts the fork (OPR-5): the fork is the one run it returns.
fn sends_the_fork(s: &mut Store, from_step: u32, once: Option<&str>) -> String {
    let id = the_run(s).id;
    let e = explained(s);
    assert!(matches!(e.reason, Reason::Failed { .. }), "{e:?}");
    let [next] = e.next.as_slice() else {
        panic!("one next: {:?}", e.next);
    };
    assert_eq!(
        (next.operation, next.request.as_str(), next.scope),
        (
            "ForkRun",
            format!(r#"{{"run_id":"{id}","from_step":{from_step}}}"#).as_str(),
            Scope::Write
        )
    );
    let again = once.map(|name| format!(", and begins the once step {from_step} {name:?} again"));
    assert_eq!(
        next.effect
            .split_once(", and begins")
            .map(|(_, rest)| format!(", and begins{rest}")),
        again,
        "{next:?}"
    );
    let cmd = Command::Fork {
        run_id: id.to_string(),
        from_step,
        code: None,
        idempotency_key: None,
    };
    let Outcome::RunStarted {
        run,
        duplicate: false,
    } = s.outcome(cmd, &key(3)).unwrap()
    else {
        panic!("the fork is started");
    };
    let fork = s.runs[&run.to_string()].clone();
    assert_eq!(
        (fork.status, fork.forked_from, &fork.origin),
        (
            Status::Queued,
            Some(ForkSource {
                run_id: id,
                step: from_step
            }),
            &s.runs[&id.to_string()].origin
        )
    );
    next.effect.clone()
}

/// A run with steps 1 "reserve" and 2 "pay" completed in its first execution: its lease.
fn two_steps() -> (Store, String) {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    for (p, name) in [(1, "reserve"), (2, "pay")] {
        s.outcome(begin(&lease, p, name), &key(1)).unwrap();
        s.outcome(complete_step(&lease, p, b"1"), &key(1)).unwrap();
    }
    (s, lease)
}

/// XPL-008, OPR-5: a run failed naming a step's final failure forks from that step, carrying
/// the steps before it.
#[test]
fn a_run_failed_at_a_step_forks_from_that_step() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    s.outcome(begin(&lease, 2, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 2, "declined", true), &key(1))
        .unwrap();
    let cmd = Command::FailRun {
        lease,
        failed_step: Some(2),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    s.outcome(cmd, &key(1)).unwrap();
    let effect = sends_the_fork(&mut s, 2, None);
    assert_eq!(
        effect,
        "makes a new run from step 2, on the function's code label, with this run's input and \
         its outcome of step 1"
    );
}

/// XPL-009 and the 0.4 amendment, OPR-5: a step-order failure forks from the step it names,
/// whether a begin named it another way or `CompleteRun` reported fewer steps than the run has, as
/// the first step the code did not ask for.
#[test]
fn a_run_failed_on_its_step_order_forks_from_the_changed_step() {
    let (mut s, lease) = two_steps();
    let lease = again(&mut s, &lease);
    s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    s.outcome(begin(&lease, 2, "charge"), &key(1)).unwrap();
    let error = the_run(&s).error.unwrap();
    assert_eq!(
        (error.code.as_deref(), error.step),
        (Some("ironflowx.step_order"), step_ref(2, "pay"))
    );
    sends_the_fork(&mut s, 2, None);

    let (mut s, lease) = two_steps();
    s.outcome(begin(&lease, 3, "ship"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 3, b"3"), &key(1)).unwrap();
    s.outcome(complete(&lease, 1), &key(1)).unwrap();
    let error = the_run(&s).error.unwrap();
    assert_eq!(
        (error.code.as_deref(), error.step),
        (Some("ironflowx.step_order"), step_ref(2, "pay")),
        "the first step the code did not ask for, of three"
    );
    let effect = sends_the_fork(&mut s, 2, None);
    assert!(effect.ends_with("its outcome of step 1"), "{effect}");
}

/// XPL-010, O11, OPR-5: a `once` step whose outcome is unknown forks from that step, and the
/// effect says the fork begins it again.
#[test]
fn a_fork_that_would_repeat_a_once_step_says_so() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin_with(&lease, 1, "pay", true, None), &key(1))
        .unwrap();
    s.time += 60_000;
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(2)).unwrap() else {
        panic!("a lapsed lease is taken");
    };
    let lease = claim.lease.to_string();
    let Outcome::StepBegun(Begun::Failed { error }) = s
        .outcome(begin_with(&lease, 1, "pay", true, None), &key(2))
        .unwrap()
    else {
        panic!("an unknown outcome");
    };
    assert_eq!(error.code.as_deref(), Some("ironflowx.unknown_outcome"));
    let cmd = Command::FailRun {
        lease,
        failed_step: Some(1),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    s.outcome(cmd, &key(2)).unwrap();
    let effect = sends_the_fork(&mut s, 1, Some("pay"));
    assert_eq!(
        effect,
        "makes a new run from step 1, on the function's code label, with this run's input, and \
         begins the once step 1 \"pay\" again"
    );
}

/// XPL-011, XPL-020, OPR-5: a run whose body failed for good forks from one past its last step
/// with an outcome, 1,001 when all 1,000 have one; with a step open, from that step.
#[test]
fn a_run_whose_body_failed_forks_from_past_its_last_step() {
    let (mut s, lease) = two_steps();
    s.outcome(fail_body(&lease, true), &key(1)).unwrap();
    let error = the_run(&s).error.unwrap();
    assert_eq!((error.code.as_deref(), error.step), (Some("bug"), None));
    let effect = sends_the_fork(&mut s, 3, None);
    assert_eq!(
        effect,
        "makes a new run from step 3, on the function's code label, with this run's input and \
         its outcomes of steps 1 to 2"
    );

    // A body failure with the code and message of a step's final failure is still the body's:
    // past that step, which is carried, not begun again.
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin_with(&lease, 1, "pay", true, None), &key(1))
        .unwrap();
    s.outcome(fail_step(&lease, 1, "bug", true), &key(1))
        .unwrap();
    s.outcome(fail_body(&lease, true), &key(1)).unwrap();
    let error = the_run(&s).error.unwrap();
    let step = s
        .tables
        .steps
        .values()
        .next()
        .unwrap()
        .error
        .clone()
        .unwrap();
    assert_eq!(
        (&error.code, &error.message, error.step),
        (&step.code, &step.message, None)
    );
    sends_the_fork(&mut s, 2, None);

    // Before its first step: from step 1, carrying nothing.
    let (mut s, lease) = claimed();
    s.outcome(fail_body(&lease.to_string(), true), &key(1))
        .unwrap();
    let effect = sends_the_fork(&mut s, 1, None);
    assert_eq!(
        effect,
        "makes a new run from step 1, on the function's code label, with this run's input"
    );

    // A run an event created: the fork keeps the event, and says so.
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, named_fn("charge", &["order.placed"])).unwrap();
    let new = stored_event(&mut s, 7, "order.placed");
    s.trigger(&[new], &key(2)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    s.outcome(fail_body(&claim.lease.to_string(), true), &key(1))
        .unwrap();
    let effect = sends_the_fork(&mut s, 1, None);
    assert_eq!(
        effect,
        "makes a new run from step 1, on the function's code label, with this run's event"
    );

    let (mut s, lease) = two_steps();
    s.outcome(begin_with(&lease, 3, "ship", true, None), &key(1))
        .unwrap();
    s.outcome(fail_body(&lease, true), &key(1)).unwrap();
    sends_the_fork(&mut s, 3, Some("ship"));

    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    for p in 1..=1_000 {
        s.outcome(begin(&lease, p, "s"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, p, b"1"), &key(1)).unwrap();
    }
    s.outcome(fail_body(&lease, true), &key(1)).unwrap();
    let effect = sends_the_fork(&mut s, 1_001, None);
    assert_eq!(
        effect,
        "makes a new run from step 1001, on the function's code label, with this run's input \
         and its outcomes of steps 1 to 1000"
    );
}

/// XPL-012, OPR-5: a run that lost ten executors forks from the step it left open; with none
/// open, from one past its last step.
#[test]
fn a_run_that_lost_ten_executors_forks_from_its_open_step() {
    for open in [true, false] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
        if open {
            s.outcome(begin(&lease, 2, "pay"), &key(1)).unwrap();
        }
        for _ in 0..9 {
            claim_10_again(&mut s);
        }
        s.time += 60_000;
        assert_eq!(claim_10(&mut s, &key(2)), None, "the tenth loss fails it");
        let error = the_run(&s).error.unwrap();
        assert_eq!(
            (error.code.as_deref(), error.step),
            (Some("ironflowx.executor_lost"), None),
            "{open}"
        );
        sends_the_fork(&mut s, 2, None);
    }
}

/// XPL-019, OPR-5: a run that asked for too many steps forks from step 1, and says when step 1 is
/// `once`, which the fork begins again.
#[test]
fn a_run_that_asked_for_too_many_steps_forks_from_the_start() {
    for once in [false, true] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        for p in 1..=1_000 {
            let cmd = begin_with(&lease, p, "s", once && p == 1, None);
            s.outcome(cmd, &key(1)).unwrap();
            s.outcome(complete_step(&lease, p, b"1"), &key(1)).unwrap();
        }
        s.outcome(begin(&lease, 1_001, "s"), &key(1)).unwrap();
        let error = the_run(&s).error.unwrap();
        assert_eq!(
            (error.code.as_deref(), error.step),
            (Some("ironflowx.too_many_steps"), None)
        );
        sends_the_fork(&mut s, 1, once.then_some("s"));
    }
}

/// XPL-021's `released` and `relabelled` rows: a waiting run is queued because of the latest
/// entry that queued it, a relabel during a retry delay among them.
#[test]
fn a_waiting_run_says_the_last_thing_that_queued_it() {
    let because = |s: &Store| match explain_at(s, &the_run(s).id.to_string(), s.time).reason {
        Reason::WaitingForClaim { queued_because, .. } => queued_because,
        other => panic!("not waiting: {other:?}"),
    };
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(release(&lease), &key(1)).unwrap();
    assert_eq!(because(&s), QueuedBecause::Released);

    let (mut s, lease) = claimed();
    s.outcome(begin(&lease.to_string(), 1, "pay"), &key(1))
        .unwrap();
    s.outcome(relabel(the_run(&s).id, "v2", false), &key(3))
        .unwrap();
    assert_eq!(because(&s), QueuedBecause::Relabelled);

    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "declined", false), &key(1))
        .unwrap();
    s.outcome(relabel(the_run(&s).id, "v2", false), &key(3))
        .unwrap();
    s.time = the_run(&s).due_at.unwrap().as_millis();
    assert_eq!(because(&s), QueuedBecause::Relabelled);
}

/// XPL-016, OPR-3: an unknown run, or an ID that does not parse, is not found; a failed read is
/// the store's error; an explanation changes nothing.
#[test]
fn an_unknown_run_is_not_found_and_explaining_changes_nothing() {
    let (s, _) = claimed();
    for id in ["0190b5f0-0000-7000-8000-00000000ffff", "no ID"] {
        let r = explain(&s.tables, id, now(s.time), now(s.opened));
        let Err(Error::Refused(r)) = r else {
            panic!("{r:?}")
        };
        assert_eq!(
            (r.kind(), r.message()),
            (ErrorKind::NotFound, "run not found")
        );
    }
    let id = the_run(&s).id.to_string();
    let view = Failing {
        store: &s,
        read: "run",
    };
    assert_eq!(
        explain(&view, &id, now(s.time), now(s.opened)),
        Err(Error::Store("run failed".into()))
    );
    let held = tables_of(&s);
    assert_eq!(explained(&s), explained(&s));
    assert_eq!(tables_of(&s), held);
}

/// A read an explanation makes that fails is the store's error, of a run in each state that makes
/// it: waiting, its function, its label's leases and its journal; lapsed, its function and its
/// label's leases; in a retry delay, its function and its step; failed, a step its fork reads. A
/// held run with no step open names none.
#[test]
fn a_failed_read_fails_the_explanation() {
    let fails = |s: &Store, millis: i64, reads: &[&'static str]| {
        let id = the_run(s).id.to_string();
        for read in reads {
            let view = Failing { store: s, read };
            assert_eq!(
                explain(&view, &id, now(millis), now(s.opened)),
                Err(Error::Store(format!("{read} failed"))),
                "{read}"
            );
        }
    };
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let id = the_run(&s).id.to_string();
    let Reason::Leased { step, .. } = explain_at(&s, &id, s.time).reason else {
        panic!("held");
    };
    assert_eq!(step, None, "no step is open");
    fails(&s, s.time + 10_000_000, &["function", "held"]);
    s.outcome(release(&lease), &key(1)).unwrap();
    fails(&s, s.time, &["function", "held", "queued_because"]);

    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "declined", false), &key(1))
        .unwrap();
    fails(&s, s.time, &["function", "step"]);

    // A failed run's fork reads the step it begins with, for `once`, and the last step begun, for
    // an outcome, when its error names no step.
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&lease, 1, "declined", true), &key(1))
        .unwrap();
    let cmd = Command::FailRun {
        lease,
        failed_step: Some(1),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    s.outcome(cmd, &key(1)).unwrap();
    fails(&s, s.time, &["step"]);
    let (mut s, lease) = two_steps();
    s.outcome(fail_body(&lease, true), &key(1)).unwrap();
    fails(&s, s.time, &["step"]);
}

/// The numbers of a page's entries.
fn numbers(page: &JournalPage) -> Vec<u32> {
    page.entries.iter().map(|e| e.number).collect()
}

/// What a page's 3 MiB counts of each kind: an input, an output, or an error's code and message,
/// in bytes.
#[test]
fn a_journal_entry_counts_its_inputs_outputs_and_errors_in_bytes() {
    let error = |code: Option<&str>| RunError {
        code: code.map(str::to_owned),
        message: "é!".into(),
        step: Some(StepRef {
            position: 1,
            name: "a long step name".into(),
        }),
    };
    let at = Timestamp::from_millis(T);
    let event: EventId = "0190b5f0-0000-7000-8000-000000000001".parse().unwrap();
    let created = |origin| JournalKind::Created {
        function: "charge".into(),
        code: "v1".into(),
        origin,
        deadline: None,
    };
    let began = |input| JournalKind::StepBegan {
        execution: 1,
        position: 1,
        name: "reserve".into(),
        once: true,
        input,
        sleep_until: None,
        deadline: None,
    };
    for (kind, bytes) in [
        (created(Origin::Input(b"[1, 2]".to_vec())), 6),
        (created(Origin::Event(event)), 0),
        (
            JournalKind::Claimed {
                execution: 1,
                lease_until: at,
                lost_leases: Some(3),
            },
            0,
        ),
        (
            JournalKind::Released {
                execution: 1,
                due_at: at,
            },
            0,
        ),
        (began(Some(b"\"abc\"".to_vec())), 5),
        (began(None), 0),
        (
            JournalKind::StepCompleted {
                execution: 1,
                position: 1,
                output: b"1234".to_vec(),
            },
            4,
        ),
        (
            JournalKind::StepFailed {
                execution: 1,
                position: 1,
                error: error(Some("déclined")),
                attempt: 1,
                due_at: Some(at),
            },
            9 + 3,
        ),
        (
            JournalKind::BodyFailed {
                execution: 1,
                error: error(None),
                attempt: 1,
                due_at: at,
            },
            3,
        ),
        (
            JournalKind::Completed {
                execution: 1,
                output: b"[ ]".to_vec(),
            },
            3,
        ),
        (
            JournalKind::Failed {
                execution: 1,
                error: error(Some("x")),
                lost_leases: None,
                body_failures: 0,
            },
            1 + 3,
        ),
        (
            JournalKind::ForkTo {
                run: event.to_string().parse().unwrap(),
                step: 2,
            },
            0,
        ),
        (
            JournalKind::ForkFrom {
                function: "charge".into(),
                code: "v2".into(),
                origin: Origin::Input(b"[1]".to_vec()),
                source: ironflowx_execution::ForkSource {
                    run_id: event.to_string().parse().unwrap(),
                    step: 2,
                },
                deadline: None,
            },
            3,
        ),
        (
            JournalKind::Carried {
                position: 1,
                name: "reserve".into(),
                once: false,
                input: Some(b"\"ab\"".to_vec()),
                output: Some(b"12".to_vec()),
                error: Some(error(Some("x"))),
                origin: event.to_string().parse().unwrap(),
            },
            4 + 2 + 1 + 3,
        ),
    ] {
        let entry = JournalEntry {
            number: 1,
            at,
            by: key(1),
            kind,
        };
        assert_eq!(entry.payload_bytes(), bytes, "{:?}", entry.kind);
    }
}

/// With no limit a page is the next 20 entries: of 19, 20 or 21, as many as there are up to 20,
/// and a cursor only when one is left, which the next page starts after.
#[test]
fn a_journal_page_is_twenty_entries_with_no_limit() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let run = the_run(&s).id.to_string();
    // `created` and `claimed`, then two per step.
    let mut stored = 2;
    for position in 1..=10 {
        for cmd in [
            begin(&lease, position, "s"),
            complete_step(&lease, position, b"1"),
        ] {
            s.outcome(cmd, &key(1)).unwrap();
            stored += 1;
            if stored >= 19 {
                let page = journal_page(&s.tables, &run, None, None, None).unwrap();
                let expected: Vec<u32> = (1..=stored.min(20)).collect();
                assert_eq!(numbers(&page), expected, "of {stored}");
                assert_eq!(page.next.is_some(), stored > 20, "of {stored}");
            }
        }
    }
    assert_eq!(stored, 22);
    let first = journal_page(&s.tables, &run, None, None, None).unwrap();
    let next = first.next.as_deref();
    assert_eq!(next, Some(format!("{}.{run}.20", token(1)).as_str()));
    let second = journal_page(&s.tables, &run, None, None, next).unwrap();
    assert_eq!((numbers(&second), second.next), (vec![21, 22], None));
}

/// A run of 202 entries: 1, 20 and 200 as a limit give that many, 201 gives 200, and each next
/// page starts after the last and has a cursor only when an entry is left.
#[test]
fn a_journal_page_limit_is_clamped_at_200() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let run = the_run(&s).id.to_string();
    for position in 1..=100 {
        s.outcome(begin(&lease, position, "s"), &key(1)).unwrap();
        s.outcome(complete_step(&lease, position, b"1"), &key(1))
            .unwrap();
    }
    for (limit, first) in [(1, 1), (20, 20), (200, 200), (201, 200)] {
        let page = journal_page(&s.tables, &run, None, Some(limit), None).unwrap();
        let expected: Vec<u32> = (1..=first).collect();
        assert_eq!(numbers(&page), expected, "limit {limit}");
        let next = page.next.as_deref();
        let rest = journal_page(&s.tables, &run, None, Some(201), next).unwrap();
        let last = (first + 200).min(202);
        let expected: Vec<u32> = (first + 1..=last).collect();
        assert_eq!(numbers(&rest), expected, "after {limit}");
        assert_eq!(rest.next.is_some(), last < 202, "after {limit}");
    }
}

/// A position gives that step's entries only, on every page; one never reached, an empty page;
/// 0 is `Invalid` with reason `position_out_of_range`, and nothing else is.
#[test]
fn a_journal_read_by_position_is_that_steps_entries() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    let run = the_run(&s).id.to_string();
    // 3 and 4 step 1, 5 and 6 step 2, and step 3's begin at 7.
    s.outcome(begin(&lease, 1, "reserve"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    s.outcome(begin(&lease, 2, "pay"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 2, b"2"), &key(1)).unwrap();
    s.outcome(begin(&lease, 3, "ship"), &key(1)).unwrap();
    let page = journal_page(&s.tables, &run, Some(2), None, None).unwrap();
    assert_eq!((numbers(&page), page.next), (vec![5, 6], None));
    let first = journal_page(&s.tables, &run, Some(2), Some(1), None).unwrap();
    assert_eq!(numbers(&first), [5]);
    let next = first.next.as_deref();
    assert_eq!(next, Some(format!("{}.{run}.5", token(1)).as_str()));
    let second = journal_page(&s.tables, &run, Some(2), Some(1), next).unwrap();
    assert_eq!((numbers(&second), second.next), (vec![6], None));
    let empty = journal_page(&s.tables, &run, Some(9), None, None).unwrap();
    assert_eq!(
        empty,
        JournalPage {
            entries: vec![],
            next: None
        }
    );
    let max = journal_page(&s.tables, &run, Some(u32::MAX), None, None).unwrap();
    assert_eq!(max.entries, []);
    let Err(Error::Refused(r)) = journal_page(&s.tables, &run, Some(0), None, None) else {
        panic!("position 0 was read");
    };
    assert_eq!(
        (r.kind(), r.message(), r.reason()),
        (
            ErrorKind::Invalid,
            "a position is at least 1",
            Some("position_out_of_range")
        )
    );
}

/// A cursor that does not decode, is another incarnation's, or is another run's, is `Invalid`
/// with no reason, as every list's cursor is.
#[test]
fn a_journal_cursor_is_this_incarnations_and_this_runs() {
    let (mut s, lease) = claimed();
    let run = the_run(&s).id.to_string();
    s.outcome(begin(&lease.to_string(), 1, "s"), &key(1))
        .unwrap();
    let other = "0190b5f0-0000-7000-8000-000000000999";
    let (t, t2) = (token(1), token(2));
    let upper = run.to_uppercase();
    for cursor in [
        String::new(),
        "x".into(),
        format!("{t}"),
        format!("{t}.1"),
        format!("{t}.{run}"),
        format!("{t}.{run}."),
        format!("{t}.{run}.x"),
        format!("{t}.{run}.01"),
        format!("{t}.{run}.+1"),
        format!("{t}.{run}.-1"),
        format!("{t}.{run}.4294967296"),
        format!("{t}.{upper}.1"),
        format!("{t}.{other}.1"),
        format!("{t2}.{run}.1"),
        format!("{t}..{run}.1"),
    ] {
        let read = journal_page(&s.tables, &run, None, None, Some(&cursor));
        let Err(Error::Refused(r)) = read else {
            panic!("{cursor:?} was read: {read:?}");
        };
        assert_eq!(
            (r.kind(), r.message(), r.reason()),
            (ErrorKind::Invalid, "invalid cursor", None),
            "{cursor:?}"
        );
    }
    // The run's own cursor, at 0 and at the greatest number: from the first entry, and none.
    let first = journal_page(&s.tables, &run, None, None, Some(&format!("{t}.{run}.0")));
    assert_eq!(numbers(&first.unwrap()), [1, 2, 3]);
    let past = format!("{t}.{run}.{}", u32::MAX);
    let past = journal_page(&s.tables, &run, None, None, Some(&past)).unwrap();
    assert_eq!(
        past,
        JournalPage {
            entries: vec![],
            next: None
        }
    );
}

/// The order of the checks: a run ID that does not parse, then the cursor, then the position,
/// then whether the run exists.
#[test]
fn a_journal_read_checks_the_id_then_the_cursor_then_the_position_then_the_run() {
    let (s, lease) = claimed();
    let run = lease.run.to_string();
    let unknown = "0190b5f0-0000-7000-8000-000000000999";
    let refusal = |id: &str, position, cursor| {
        let Err(Error::Refused(r)) = journal_page(&s.tables, id, position, None, cursor) else {
            panic!("{id} was read");
        };
        (r.kind(), r.reason())
    };
    let not_found = (ErrorKind::NotFound, None);
    let cursor = (ErrorKind::Invalid, None);
    let position = (ErrorKind::Invalid, Some("position_out_of_range"));
    assert_eq!(refusal("not a run", Some(0), Some("x")), not_found);
    assert_eq!(refusal(&run, Some(0), Some("x")), cursor);
    assert_eq!(refusal(unknown, Some(0), None), position);
    assert_eq!(refusal(unknown, None, Some("x")), cursor);
    assert_eq!(refusal(unknown, Some(1), None), not_found);
}

/// A page's first entry takes its execution from the latest claim before it, and a failure's
/// attempt counts the failures before it of its step that count, or of the body, on a page by
/// position too: a step failed in each of three executions, then the body in a fourth.
#[test]
fn a_journal_page_takes_execution_and_attempt_from_the_rows_before_it() {
    let (mut s, lease) = claimed();
    let first = lease.to_string();
    let run = the_run(&s).id.to_string();
    s.outcome(begin(&first, 1, "pay"), &key(1)).unwrap();
    s.outcome(fail_step(&first, 1, "declined", false), &key(1))
        .unwrap();
    let second = claim_due(&mut s, &key(2));
    s.outcome(begin(&second, 1, "pay"), &key(2)).unwrap();
    s.outcome(fail_step(&second, 1, "declined", false), &key(2))
        .unwrap();
    let third = claim_due(&mut s, &key(2));
    s.outcome(begin(&third, 1, "pay"), &key(2)).unwrap();
    s.outcome(fail_step(&third, 1, "declined", false), &key(2))
        .unwrap();
    let fourth = claim_due(&mut s, &key(1));
    s.outcome(fail_body(&fourth, false), &key(1)).unwrap();
    let fifth = claim_due(&mut s, &key(1));
    s.outcome(fail_body(&fifth, false), &key(1)).unwrap();
    let whole = journal(&s);
    let attempts = |entries: &[JournalEntry]| {
        let of = |e: &JournalEntry| match e.kind {
            JournalKind::StepFailed {
                execution, attempt, ..
            }
            | JournalKind::BodyFailed {
                execution, attempt, ..
            } => Some((e.number, execution, attempt)),
            _ => None,
        };
        entries.iter().filter_map(of).collect::<Vec<_>>()
    };
    assert_eq!(
        attempts(&whole),
        [(4, 1, 1), (7, 2, 2), (10, 3, 3), (12, 4, 1), (14, 5, 2)]
    );
    // From the last failure of the step on: every row before it is before the page.
    let cursor = format!("{}.{run}.9", token(1));
    let page = journal_page(&s.tables, &run, None, None, Some(&cursor)).unwrap();
    assert_eq!(
        attempts(&page.entries),
        [(10, 3, 3), (12, 4, 1), (14, 5, 2)]
    );
    let page = journal_page(&s.tables, &run, Some(1), None, Some(&cursor)).unwrap();
    assert_eq!(attempts(&page.entries), [(10, 3, 3)]);
    let cursor = format!("{}.{run}.11", token(1));
    let page = journal_page(&s.tables, &run, None, None, Some(&cursor)).unwrap();
    assert_eq!(attempts(&page.entries), [(12, 4, 1), (14, 5, 2)]);
    // A body failure before the page counts toward the attempt of one on it.
    let after_body = format!("{}.{run}.13", token(1));
    let page = journal_page(&s.tables, &run, None, None, Some(&after_body)).unwrap();
    assert_eq!(attempts(&page.entries), [(14, 5, 2)]);
    // The rows before a page are read for it: a read that fails is the store's error. A first
    // page has none to read.
    let failing = Failing {
        store: &s,
        read: "journal_before",
    };
    let read = journal_page(&failing, &run, None, None, Some(&cursor));
    assert_eq!(read, Err(Error::Store("journal_before failed".into())));
    assert!(journal_page(&failing, &run, None, None, None).is_ok());
}

// ---- Sleep ----

fn sleep(lease: &str, position: u32, name: &str, seconds: u32) -> Command {
    Command::BeginStep {
        lease: lease.to_owned(),
        position,
        name: name.to_owned(),
        once: false,
        input: None,
        sleep_seconds: Some(seconds),
        sleep_until: None,
        timeout_seconds: None,
    }
}

/// TMR-001, TMR-003, TMR-5, OPR-1 and OPR-4: a sleep queues the run until its due time with no
/// lease and ends the execution, counting nothing; no claim takes it before then, and explain says
/// sleeping until the same instant a claim takes it; the execution that claims it then completes
/// the sleep with output null, once. The journal replays to the run at each point.
#[test]
fn a_sleep_queues_the_run_until_its_due_time_and_completes_once() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.outcome(begin(&lease, 1, "load"), &key(1)).unwrap();
    s.outcome(complete_step(&lease, 1, b"7"), &key(1)).unwrap();
    s.time += 1_000;
    let due = Timestamp::from_millis(s.time + 3_600_000);
    let slept = s.run_cmd(sleep(&lease, 2, "nap", 3600), &key(1)).unwrap();
    let (outcome, entries, events) = slept.into_parts();
    assert_eq!(outcome, Outcome::StepBegun(Begun::Sleeping { due_at: due }));
    let run = the_run(&s).id;
    assert!(
        matches!(
            entries.as_slice(),
            [
                Entry::StepBegan { position: 2, .. },
                Entry::SleepScheduled { run: r, position: 2, due_at },
            ] if *r == run && *due_at == due
        ),
        "{entries:?}"
    );
    assert!(events.is_empty());
    let r = the_run(&s);
    assert_eq!(
        (r.status, r.due_at, r.lease_until, r.lost_leases, r.retry),
        (Status::Queued, Some(due), None, 0, None)
    );
    assert_eq!(s.step(r.id, 2).unwrap().sleep_until, Some(due));
    assert_replays(&s);
    // The execution is over: a begin is a conflict, and a release answers the due time and
    // appends nothing.
    let refused = s.outcome(begin(&lease, 3, "send"), &key(1)).unwrap_err();
    assert_eq!(
        kind_and_hint(&refused),
        (ErrorKind::Conflict, Some("this execution is over"))
    );
    let released = s.run_cmd(release(&lease), &key(1)).unwrap().into_parts();
    assert_eq!(released.0, Outcome::Released { due_at: due });
    assert!(released.1.is_empty(), "{:?}", released.1);
    // A millisecond before the due time: sleeping, and no claim; at it: waiting, and a claim.
    s.time = due.as_millis() - 1;
    assert_eq!(
        explained(&s).reason,
        Reason::Sleeping {
            due_at: due,
            step: step_ref(2, "nap").unwrap(),
        }
    );
    assert_eq!(explained(&s).next, []);
    assert_eq!(
        s.outcome(claim(&["charge@v1"]), &key(1)),
        Ok(Outcome::Claimed(None))
    );
    s.time = due.as_millis();
    assert!(
        matches!(
            explained(&s).reason,
            Reason::WaitingForClaim {
                since,
                queued_because: QueuedBecause::Slept,
                ..
            } if since == due
        ),
        "{:?}",
        explained(&s).reason
    );
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim at the due time");
    };
    assert_eq!(claim.lease.execution, 2);
    let lease = claim.lease.to_string();
    assert_eq!(
        s.outcome(begin(&lease, 1, "load"), &key(1)),
        Ok(Outcome::StepBegun(Begun::Completed {
            output: b"7".to_vec()
        }))
    );
    // Whatever the begin asks, the recorded sleep answers: completed, null, written once.
    let null = Outcome::StepBegun(Begun::Completed {
        output: b"null".to_vec(),
    });
    let woke = s
        .run_cmd(begin(&lease, 2, "nap"), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!(woke.0, null);
    assert!(
        matches!(
            woke.1.as_slice(),
            [Entry::StepCompleted { position: 2, output, .. }, Entry::LeaseRenewed { .. }]
                if output == b"null"
        ),
        "{:?}",
        woke.1
    );
    assert_replays(&s);
    let again = s
        .run_cmd(sleep(&lease, 2, "nap", 60), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!((again.0, again.1), (null, Vec::new()));
    let r = the_run(&s);
    assert_eq!(
        (r.status, r.execution, r.lost_leases),
        (Status::Running, 2, 0)
    );
    assert_eq!(
        s.outcome(begin(&lease, 3, "send"), &key(1)),
        Ok(Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None
        }))
    );
    assert_replays(&s);
}

fn sleep_until(lease: &str, position: u32, name: &str, until: i64) -> Command {
    Command::BeginStep {
        lease: lease.to_owned(),
        position,
        name: name.to_owned(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: Some(Timestamp::from_millis(until)),
        timeout_seconds: None,
    }
}

/// A store whose run slept in step 1 "nap" for an hour from `T + 1_000`, and was claimed again
/// once due: the second lease, and the due time.
fn woke() -> (Store, String, Timestamp) {
    let (mut s, lease) = claimed();
    s.time += 1_000;
    let slept = s.outcome(sleep(&lease.to_string(), 1, "nap", 3600), &key(1));
    let Ok(Outcome::StepBegun(Begun::Sleeping { due_at })) = slept else {
        panic!("sleeping: {slept:?}");
    };
    s.time = due_at.as_millis();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim at the due time");
    };
    (s, claim.lease.to_string(), due_at)
}

/// What the begin that completes a woken sleep of step 1 "nap" writes: its outcome and a renewal of
/// the waking execution's 60-second lease from now.
fn woken(s: &Store, run: RunId) -> Vec<Entry> {
    vec![
        Entry::StepCompleted {
            run,
            position: 1,
            output: b"null".to_vec(),
        },
        Entry::LeaseRenewed {
            run,
            lease_until: Timestamp::from_millis(s.time + 60_000),
        },
    ]
}

/// A `sleep_seconds` is due after the begin even where the time saturates at the last timestamp:
/// only a `sleep_until` that has passed completes at once.
#[test]
fn a_relative_sleep_at_the_last_timestamp_still_sleeps() {
    let mut s = Store {
        time: i64::MAX - 500,
        ..Store::default()
    };
    s.outcome(Command::PutFunction(definition()), &key(1))
        .unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    s.time = i64::MAX;
    let slept = s.outcome(sleep(&claim.lease.to_string(), 1, "nap", 1), &key(1));
    let due_at = Timestamp::from_millis(i64::MAX);
    assert_eq!(slept, Ok(Outcome::StepBegun(Begun::Sleeping { due_at })));
    assert_replays(&s);
}

/// TMR-5, T4: a begin of a step first begun as a sleep answers by the due time its first begin
/// recorded, whatever it asks: with a longer sleep, with a `sleep_until` still ahead, or with no
/// sleep field, it completes with null, once, and the due time does not move. A sleep field the
/// checks refuse is refused there too, before the sleep completes and after.
#[test]
fn a_second_begin_of_a_sleep_answers_by_the_recorded_due_time() {
    type Ask = fn(&str, i64) -> Command;
    let asks: [(&str, Ask); 3] = [
        ("another duration", |lease, _| sleep(lease, 1, "nap", 7200)),
        ("a sleep_until ahead", |lease, now| {
            sleep_until(lease, 1, "nap", now + 86_400_000)
        }),
        ("no sleep field", |lease, _| begin(lease, 1, "nap")),
    ];
    for (asked, cmd) in asks {
        let (mut s, lease, due) = woke();
        s.time += 1_000;
        let (outcome, entries, events) = s
            .run_cmd(cmd(&lease, s.time), &key(1))
            .unwrap()
            .into_parts();
        let null = Outcome::StepBegun(Begun::Completed {
            output: b"null".to_vec(),
        });
        assert_eq!(outcome, null, "{asked}");
        let r = the_run(&s);
        assert_eq!(entries, woken(&s, r.id), "{asked}");
        assert!(events.is_empty(), "{asked}");
        assert_eq!(s.step(r.id, 1).unwrap().sleep_until, Some(due), "{asked}");
        assert_eq!((r.status, r.execution), (Status::Running, 2), "{asked}");
        // Asked again, it answers the recorded outcome and appends nothing.
        let again = s.run_cmd(cmd(&lease, s.time), &key(1)).unwrap();
        assert_eq!(
            again.into_parts(),
            (null, Vec::new(), Vec::new()),
            "{asked}"
        );
        assert_replays(&s);
    }
    // "Whatever its valid duration": every begin's sleep fields are checked first, before the
    // fence and before the recorded sleep answers, so a refused field is refused on a later begin,
    // before the sleep completes and after, and records nothing (D172).
    let refused: [(&str, Ask); 4] = [
        ("0 seconds", |lease, _| sleep(lease, 1, "nap", 0)),
        ("31,622,401 seconds", |lease, _| {
            sleep(lease, 1, "nap", 31_622_401)
        }),
        ("366 days and 1 ms ahead", |lease, now| {
            sleep_until(lease, 1, "nap", now + 31_622_400_000 + 1)
        }),
        ("both fields", |lease, now| {
            let mut both = sleep(lease, 1, "nap", 60);
            if let Command::BeginStep { sleep_until, .. } = &mut both {
                *sleep_until = Some(Timestamp::from_millis(now + 60_000));
            }
            both
        }),
    ];
    let (mut s, lease, _) = woke();
    let null = Outcome::StepBegun(Begun::Completed {
        output: b"null".to_vec(),
    });
    let refuse_all = |s: &mut Store, when: &str| {
        for (case, cmd) in refused {
            let e = s.outcome(cmd(&lease, s.time), &key(1)).unwrap_err();
            let got = (e.kind(), e.reason());
            let want = (ErrorKind::Invalid, Some("sleep_out_of_range"));
            assert_eq!(got, want, "{case}, {when} the sleep completes");
        }
    };
    refuse_all(&mut s, "before");
    // Nothing was recorded: the next begin is the one that completes the sleep.
    let (outcome, entries, _) = s
        .run_cmd(begin(&lease, 1, "nap"), &key(1))
        .unwrap()
        .into_parts();
    assert_eq!(outcome, null);
    assert_eq!(entries, woken(&s, the_run(&s).id));
    refuse_all(&mut s, "after");
    let again = s.run_cmd(begin(&lease, 1, "nap"), &key(1)).unwrap();
    assert_eq!(again.into_parts(), (null, Vec::new(), Vec::new()));
    assert_replays(&s);
}

/// RUN-4, T4: a sleep is checked like any step. A begin of a sleep's position under another name
/// fails the run with `ironflowx.step_order`, naming the sleep, with or without a sleep field.
#[test]
fn a_sleep_begun_under_another_name_fails_the_run_with_step_order() {
    let asks: [fn(&str) -> Command; 2] = [
        |lease| begin(lease, 1, "load"),
        |lease| sleep(lease, 1, "load", 3600),
    ];
    for cmd in asks {
        let (mut s, lease, _) = woke();
        s.time += 1_000;
        let error = RunError {
            code: Some("ironflowx.step_order".into()),
            message: r#"step 1 is "nap", not "load""#.into(),
            step: step_ref(1, "nap"),
        };
        let ended = fails_run(&mut s, cmd(&lease), &error);
        let end = failed_end(&s, &error);
        assert_eq!(
            ended,
            Outcome::StepBegun(Begun::Ended(end)),
            "{:?}",
            cmd(&lease)
        );
        assert_replays(&s);
    }
}

/// TMR-004, T4: a `sleep_until` ahead is the due time itself; one at the begin's time or before
/// it completes the step at once with null, and the execution goes on holding the run.
#[test]
fn a_sleep_until_ahead_is_the_due_time_even_1_ms_ahead_and_one_passed_completes_at_once() {
    let (mut s, lease) = claimed();
    let lease = lease.to_string();
    s.time += 1_000;
    let due = s.time + 3_600_000 + 7;
    let slept = s.outcome(sleep_until(&lease, 1, "nap", due), &key(1));
    let due = Timestamp::from_millis(due);
    assert_eq!(
        slept,
        Ok(Outcome::StepBegun(Begun::Sleeping { due_at: due }))
    );
    let r = the_run(&s);
    assert_eq!((r.status, r.due_at), (Status::Queued, Some(due)));
    assert_eq!(s.step(r.id, 1).unwrap().sleep_until, Some(due));
    assert_replays(&s);
    // It has no lower bound: 1 ms ahead sleeps until then, a claim a moment early takes nothing.
    let (mut s, lease) = claimed();
    s.time += 1_000;
    let due = s.time + 1;
    let slept = s.outcome(sleep_until(&lease.to_string(), 1, "nap", due), &key(1));
    let due = Timestamp::from_millis(due);
    assert_eq!(
        slept,
        Ok(Outcome::StepBegun(Begun::Sleeping { due_at: due }))
    );
    let r = the_run(&s);
    assert_eq!((r.status, r.due_at), (Status::Queued, Some(due)));
    assert_eq!(s.step(r.id, 1).unwrap().sleep_until, Some(due));
    assert!(matches!(
        s.outcome(claim(&["charge@v1"]), &key(1)),
        Ok(Outcome::Claimed(None))
    ));
    s.time += 1;
    assert!(matches!(
        s.outcome(claim(&["charge@v1"]), &key(1)),
        Ok(Outcome::Claimed(Some(_)))
    ));
    assert_replays(&s);
    for passed in [0, 60_000] {
        let (mut s, lease) = claimed();
        let lease = lease.to_string();
        s.time += 1_000;
        let until = s.time - passed;
        let (outcome, entries, events) = s
            .run_cmd(sleep_until(&lease, 1, "nap", until), &key(1))
            .unwrap()
            .into_parts();
        assert_eq!(
            outcome,
            Outcome::StepBegun(Begun::Completed {
                output: b"null".to_vec()
            }),
            "{passed}"
        );
        assert!(events.is_empty());
        let r = the_run(&s);
        let lease_until = Timestamp::from_millis(s.time + 60_000);
        let expected = vec![
            Entry::StepBegan {
                run: r.id,
                position: 1,
                name: "nap".into(),
                once: false,
                input: None,
                execution: 1,
            },
            Entry::StepCompleted {
                run: r.id,
                position: 1,
                output: b"null".to_vec(),
            },
            Entry::LeaseRenewed {
                run: r.id,
                lease_until,
            },
        ];
        assert_eq!(entries, expected, "{passed}");
        assert_eq!(
            (r.status, r.execution, r.lease_until),
            (Status::Running, 1, Some(lease_until)),
            "{passed}"
        );
        assert_eq!(s.step(r.id, 1).unwrap().sleep_until, None, "{passed}");
        assert_eq!(
            s.outcome(begin(&lease, 2, "send"), &key(1)),
            Ok(Outcome::StepBegun(Begun::Run {
                attempt: 1,
                timeout_at: None
            })),
            "{passed}"
        );
        assert_replays(&s);
    }
}

/// T4, Limits: `sleep_seconds` is 1 to 31,622,400, and `sleep_until` at most that many seconds
/// after the begin; outside that, or both at once, the begin is `Invalid` with reason
/// `sleep_out_of_range`. A sleep with `once`, an input or a `timeout_seconds` is `Invalid` with
/// reason `sleep_with_step_fields`. Both are checked before the fence, and nothing is appended.
#[test]
fn a_sleep_out_of_range_or_with_step_fields_is_refused_before_the_fence() {
    const MAX: u32 = 31_622_400;
    fn at(s: &Store, seconds: i64) -> Option<Timestamp> {
        Some(Timestamp::from_millis(s.time + seconds * 1_000))
    }
    type Fields = fn(&Store) -> (Option<u32>, Option<Timestamp>, bool, Option<Vec<u8>>);
    let refused: [(&str, Fields, &str); 10] = [
        (
            "0 seconds",
            |_| (Some(0), None, false, None),
            "sleep_out_of_range",
        ),
        (
            "a second too long",
            |_| (Some(MAX + 1), None, false, None),
            "sleep_out_of_range",
        ),
        (
            "a millisecond too far ahead",
            |s| {
                (
                    None,
                    Some(Timestamp::from_millis(s.time + i64::from(MAX) * 1_000 + 1)),
                    false,
                    None,
                )
            },
            "sleep_out_of_range",
        ),
        (
            "367 days ahead",
            |s| (None, at(s, 367 * 86_400), false, None),
            "sleep_out_of_range",
        ),
        (
            "both fields",
            |s| (Some(60), at(s, 60), false, None),
            "sleep_out_of_range",
        ),
        (
            "once",
            |_| (Some(60), None, true, None),
            "sleep_with_step_fields",
        ),
        (
            "an input",
            |_| (Some(60), None, false, Some(b"1".to_vec())),
            "sleep_with_step_fields",
        ),
        // A timeout sent at all: none (0), one in range and one past it.
        (
            "a timeout of 0",
            |_| (Some(60), None, false, None),
            "sleep_with_step_fields",
        ),
        (
            "a timeout of 30",
            |_| (Some(60), None, false, None),
            "sleep_with_step_fields",
        ),
        (
            "a timeout of 86401",
            |_| (Some(60), None, false, None),
            "sleep_with_step_fields",
        ),
    ];
    let messages = [
        (
            "sleep_out_of_range",
            "a sleep is sleep_seconds, 1 to 31622400, or sleep_until, at most 31622400 seconds \
             ahead, not both",
        ),
        (
            "sleep_with_step_fields",
            "a sleep has no once, no input and no timeout_seconds",
        ),
    ];
    for (case, fields, reason) in refused {
        let (mut s, lease) = claimed();
        s.time += 1_000;
        let (sleep_seconds, sleep_until, once, input) = fields(&s);
        // A good lease, and one the fence would refuse: the checks come first.
        for lease in [lease.to_string(), "not a lease".to_owned()] {
            let cmd = Command::BeginStep {
                lease,
                position: 1,
                name: "nap".into(),
                once,
                input: input.clone(),
                sleep_seconds,
                sleep_until,
                timeout_seconds: case
                    .strip_prefix("a timeout of ")
                    .map(|n| n.parse().unwrap()),
            };
            let e = s.outcome(cmd, &key(1)).unwrap_err();
            let message = messages.iter().find(|(r, _)| *r == reason).unwrap().1;
            assert_eq!(
                (e.kind(), e.reason(), e.message()),
                (ErrorKind::Invalid, Some(reason), message),
                "{case}"
            );
        }
    }
    // At each limit, the sleep is taken.
    let taken: [(&str, Fields, i64); 3] = [
        ("1 second", |_| (Some(1), None, false, None), 1_000),
        (
            "366 days",
            |_| (Some(MAX), None, false, None),
            i64::from(MAX) * 1_000,
        ),
        (
            "366 days ahead",
            |s| (None, at(s, i64::from(MAX)), false, None),
            i64::from(MAX) * 1_000,
        ),
    ];
    for (case, fields, after) in taken {
        let (mut s, lease) = claimed();
        s.time += 1_000;
        let (sleep_seconds, sleep_until, once, input) = fields(&s);
        let cmd = Command::BeginStep {
            lease: lease.to_string(),
            position: 1,
            name: "nap".into(),
            once,
            input,
            sleep_seconds,
            sleep_until,
            timeout_seconds: None,
        };
        let due_at = Timestamp::from_millis(s.time + after);
        assert_eq!(
            s.outcome(cmd, &key(1)),
            Ok(Outcome::StepBegun(Begun::Sleeping { due_at })),
            "{case}"
        );
    }
}

/// Kind 26: the run, the sleep's position and its due time; cut anywhere, it is no entry.
#[test]
fn a_sleep_is_kind_26() {
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    let entry = Entry::SleepScheduled {
        run,
        position: 2,
        due_at: Timestamp::from_millis(T + 3_600_000),
    };
    let mut expected = vec![26];
    field(&mut expected, run.to_string().as_bytes());
    expected.extend_from_slice(&2u32.to_le_bytes());
    expected.extend_from_slice(&(T + 3_600_000).to_le_bytes());
    let mut written = Vec::new();
    encode(&entry.clone().into(), &mut written);
    assert_eq!(written, expected);
    assert_eq!(decode(&mut written.as_slice()).expect("kind 26"), entry);
    for cut in 0..written.len() {
        assert_eq!(decode(&mut &written[..cut]), None, "cut at {cut}");
    }
}

fn timed(seconds: u32) -> Definition {
    Definition {
        run_timeout_seconds: Some(seconds),
        ..definition()
    }
}

fn fire(s: &mut Store, limit: u16) -> Decision {
    let limit = ironflowx_execution::FireLimit::new(limit).expect("a limit in range");
    s.run_cmd(Command::Fire { limit }, &key(9)).unwrap()
}

/// TMR-039's run row and its edge: a run timeout is 1 to 31,622,400 seconds, or 0 for none,
/// which stores none; a put of the same timeout again changes nothing. The timeout rides in its
/// companion, so kind 1 is as it was.
#[test]
fn a_run_timeout_is_taken_to_its_edge_and_refused_past_it() {
    let mut s = Store::default();
    let refused = put_def(&mut s, timed(31_622_401)).unwrap_err();
    assert_eq!(
        kind_and_hint(&refused),
        (ErrorKind::Invalid, None),
        "{refused:?}"
    );
    assert_eq!(
        refused.message(),
        "run_timeout_seconds is 1 to 31622400, or 0 for none"
    );
    assert!(s.functions.is_empty());
    let put = s
        .run_cmd(Command::PutFunction(timed(31_622_400)), &key(1))
        .unwrap();
    let (outcome, entries, _) = put.into_parts();
    let Outcome::FunctionPut { function, changed } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(changed);
    assert_eq!(function.definition.run_timeout_seconds, Some(31_622_400));
    assert_eq!(
        entries,
        [
            Entry::FunctionPut(definition()),
            Entry::FunctionTimeouts {
                function: "charge".into(),
                step: None,
                run: Some(31_622_400),
            },
        ]
    );
    assert_eq!(s.function("charge").unwrap(), Some(function));
    let again = s
        .run_cmd(Command::PutFunction(timed(31_622_400)), &key(1))
        .unwrap();
    assert!(again.into_parts().1.is_empty(), "unchanged");
    // 0 is none: the put changes the function back, with no companion.
    let none = s.run_cmd(Command::PutFunction(timed(0)), &key(1)).unwrap();
    let (outcome, entries, _) = none.into_parts();
    assert!(matches!(
        outcome,
        Outcome::FunctionPut { changed: true, .. }
    ));
    assert_eq!(entries, [Entry::FunctionPut(definition())]);
    assert_eq!(
        s.function("charge")
            .unwrap()
            .unwrap()
            .definition
            .run_timeout_seconds,
        None
    );
    put_def(&mut s, timed(1)).unwrap();
    assert_eq!(
        s.function("charge")
            .unwrap()
            .unwrap()
            .definition
            .run_timeout_seconds,
        Some(1)
    );
    // A step timeout of 0 with no run timeout is none: the put writes the function alone.
    let mut s = Store::default();
    let zero = Definition {
        step_timeout_seconds: Some(0),
        ..definition()
    };
    let (outcome, entries, _) = s
        .run_cmd(Command::PutFunction(zero), &key(1))
        .unwrap()
        .into_parts();
    let Outcome::FunctionPut { function, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(function.definition.step_timeout_seconds, None);
    assert_eq!(entries, [Entry::FunctionPut(definition())]);
    assert_eq!(
        s.function("charge")
            .unwrap()
            .unwrap()
            .definition
            .step_timeout_seconds,
        None
    );
}

/// T6: a run made by a start or an event gets its creation's time plus its function's run
/// timeout, in a companion right after its creation; its journal's `created` entry and `get_run`
/// read it, and the journal replays to it (OPR-1). A function with none makes a run with none.
#[test]
fn a_new_run_gets_its_deadline_from_its_function() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, timed(60)).unwrap();
    let started = s.run_cmd(start(), &key(1)).unwrap();
    let run = the_run(&s).id;
    let deadline = Timestamp::from_millis(T + 60_000);
    assert!(
        matches!(
            started.into_parts().1.as_slice(),
            [Entry::RunCreated { run: r, .. }, Entry::RunDeadline { run: d, deadline: at }]
                if *r == run && *d == run && *at == deadline
        ),
        "the companion follows its creation"
    );
    assert_eq!(the_run(&s).deadline, Some(deadline));
    assert!(matches!(
        &journal(&s)[0].kind,
        JournalKind::Created { deadline: Some(at), .. } if *at == deadline
    ));
    assert_replays(&s);

    // By an event, at the emit's time.
    let mut s = Store {
        time: T + 5,
        ..Store::default()
    };
    put_def(
        &mut s,
        Definition {
            run_timeout_seconds: Some(1),
            step_timeout_seconds: None,
            ..named_fn("charge", &["order.placed"])
        },
    )
    .unwrap();
    put_def(&mut s, named_fn("refund", &["order.placed"])).unwrap();
    let new = stored_event(&mut s, 1, "order.placed");
    let entries = s.trigger(&[new], &key(2)).unwrap();
    let [
        Entry::RunCreated { run, function, .. },
        Entry::RunDeadline { run: d, deadline },
        Entry::RunCreated {
            function: other, ..
        },
    ] = entries.as_slice()
    else {
        panic!("{entries:?}");
    };
    assert_eq!((function.as_str(), other.as_str()), ("charge", "refund"));
    assert_eq!((d, *deadline), (run, Timestamp::from_millis(T + 1_005)));
    let deadlines: Vec<_> = s
        .runs
        .values()
        .map(|r| (r.function.clone(), r.deadline))
        .collect();
    assert!(
        deadlines.contains(&("refund".into(), None)),
        "{deadlines:?}"
    );
    assert!(deadlines.contains(&("charge".into(), Some(*deadline))));
}

/// TMR-1 at its edge: a run's deadline is due at it, not a millisecond before; the batch is the
/// earliest first, then by run ID, at most the limit, and `next_due` is the first left, passed or
/// not. An ended run is not due.
#[test]
fn a_deadline_is_due_at_it_earliest_first() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, timed(60)).unwrap();
    for _ in 0..3 {
        s.outcome(start(), &key(1)).unwrap();
    }
    s.time += 1_000;
    s.outcome(start(), &key(1)).unwrap();
    let ids: Vec<RunId> = s.runs.values().map(|r| r.id).collect();
    let at = |ms| Timestamp::from_millis(ms);
    let limit = |n| ironflowx_execution::FireLimit::new(n).unwrap();
    let due =
        |s: &Store, now, n| ironflowx_execution::due(&s.tables, at(now), at(T), limit(n)).unwrap();
    let run = |id, ms| ironflowx_execution::Due::Run {
        run: id,
        deadline: at(ms),
    };
    assert_eq!(due(&s, T + 59_999, 500), [], "a millisecond before");
    assert_eq!(
        due(&s, T + 60_000, 500),
        [
            run(ids[0], T + 60_000),
            run(ids[1], T + 60_000),
            run(ids[2], T + 60_000)
        ]
    );
    assert_eq!(
        due(&s, T + 61_000, 2),
        [run(ids[0], T + 60_000), run(ids[1], T + 60_000)]
    );
    s.time = T + 61_000;
    let fired = fire(&mut s, 2);
    assert_eq!(
        fired.into_parts().0,
        Outcome::Fired {
            fired: 2,
            next_due: Some(at(T + 60_000)),
        },
        "the next due has passed"
    );
    let fired = fire(&mut s, 500);
    assert_eq!(
        fired.into_parts().0,
        Outcome::Fired {
            fired: 2,
            next_due: None,
        },
        "the third, then the fourth at its own deadline"
    );
    assert_eq!(due(&s, T + 99_999, 500), [], "ended runs are not due");
    let nothing = fire(&mut s, 500);
    assert_eq!(
        nothing.into_parts(),
        (
            Outcome::Fired {
                fired: 0,
                next_due: None,
            },
            Vec::new(),
            Vec::new()
        )
    );
    assert_eq!(ironflowx_execution::FireLimit::new(0), None);
    assert_eq!(ironflowx_execution::FireLimit::new(501), None);
    assert_eq!(ironflowx_execution::FireLimit::MAX.get(), 500);
}

/// TMR-4 and RUN-2: a run timeout fails a queued run and a held one once, each with
/// `ironflowx.run_timed_out` alone and its end event, counting no body failure and keeping its
/// lost leases; the held run's execution then reads it ended, and a second fire writes nothing.
/// The journal replays to each (OPR-1).
#[test]
fn a_run_timeout_fails_a_queued_run_and_a_held_one_once() {
    for held in [false, true] {
        let mut s = Store {
            time: T,
            ..Store::default()
        };
        put_def(&mut s, timed(60)).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let lease = held.then(|| claim_10(&mut s, &key(1)).expect("a due run").to_string());
        if let Some(lease) = &lease {
            s.outcome(begin(lease, 1, "pay"), &key(1)).unwrap();
        }
        s.time = T + 60_000;
        let before = the_run(&s);
        let (outcome, entries, events) = fire(&mut s, 500).into_parts();
        assert_eq!(
            outcome,
            Outcome::Fired {
                fired: 1,
                next_due: None,
            }
        );
        let error = RunError {
            code: Some("ironflowx.run_timed_out".into()),
            message: format!(
                "the run passed its deadline, {} ms after the epoch",
                T + 60_000
            ),
            step: None,
        };
        let [Entry::RunFailed(failed)] = entries.as_slice() else {
            panic!("{entries:?}");
        };
        assert_eq!((failed.run(), failed.error()), (before.id, &error));
        let [event] = events.as_slice() else {
            panic!("one end event: {events:?}");
        };
        let (name, data) = engine_event_parts(event);
        assert_eq!(name, "ironflowx.run.failed");
        assert!(
            data.contains(r#""code":"ironflowx.run_timed_out""#),
            "{data}"
        );
        let after = the_run(&s);
        assert_eq!(
            after,
            Run {
                status: Status::Failed,
                error: Some(error),
                ended_at: Some(Timestamp::from_millis(T + 60_000)),
                due_at: None,
                lease_until: None,
                ..before
            }
        );
        assert_replays(&s);
        if let Some(lease) = &lease {
            let answer = s.outcome(begin(lease, 2, "ship"), &key(1)).unwrap();
            assert!(
                matches!(
                    answer,
                    Outcome::StepBegun(Begun::Ended(RunEnd {
                        status: Status::Failed,
                        ..
                    }))
                ),
                "{answer:?}"
            );
        }
        s.time += 60_000;
        assert!(fire(&mut s, 500).into_parts().1.is_empty(), "once");
    }
}

/// TMR-3 in the rules: a `CompleteRun` accepted after the deadline and before the fire counts,
/// and the fire then finds nothing due.
#[test]
fn a_run_completed_before_the_fire_counts() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    put_def(&mut s, timed(60)).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
    s.time = T + 61_000;
    let done = Command::Complete {
        lease,
        steps: 0,
        output: None,
    };
    s.outcome(done, &key(1)).unwrap();
    assert_eq!(the_run(&s).status, Status::Completed);
    let (outcome, entries, events) = fire(&mut s, 500).into_parts();
    assert_eq!(
        (outcome, entries, events),
        (
            Outcome::Fired {
                fired: 0,
                next_due: None,
            },
            Vec::new(),
            Vec::new()
        )
    );
    assert_eq!(the_run(&s).status, Status::Completed);
}

/// Kinds 23, 24 and 25: a function's timeouts, a run's deadline and a step's; cut anywhere, each
/// is no entry. Kind 23 decodes only with each timeout it holds in range, and at least one.
#[test]
fn a_timeout_is_kind_23_a_deadline_kind_24_and_a_step_deadline_kind_25() {
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    let timeouts = |step: Option<u32>, run: Option<u32>| Entry::FunctionTimeouts {
        function: "charge".into(),
        step,
        run,
    };
    let opt = |out: &mut Vec<u8>, n: Option<u32>| match n {
        None => out.push(0),
        Some(n) => {
            out.push(1);
            out.extend_from_slice(&n.to_le_bytes());
        }
    };
    let bytes_of = |step, run| {
        let mut expected = vec![23];
        field(&mut expected, b"charge");
        opt(&mut expected, step);
        opt(&mut expected, run);
        expected
    };
    let mut deadline = vec![24];
    field(&mut deadline, run.to_string().as_bytes());
    deadline.extend_from_slice(&(T + 60_000).to_le_bytes());
    let mut step_deadline = vec![25];
    field(&mut step_deadline, run.to_string().as_bytes());
    step_deadline.extend_from_slice(&7_u32.to_le_bytes());
    step_deadline.extend_from_slice(&(T + 30_000).to_le_bytes());
    for (entry, expected) in [
        (
            timeouts(None, Some(31_622_400)),
            bytes_of(None, Some(31_622_400)),
        ),
        (timeouts(Some(86_400), None), bytes_of(Some(86_400), None)),
        (timeouts(Some(1), Some(60)), bytes_of(Some(1), Some(60))),
        (
            Entry::StepDeadline {
                run,
                position: 7,
                deadline: Timestamp::from_millis(T + 30_000),
            },
            step_deadline,
        ),
        (
            Entry::RunDeadline {
                run,
                deadline: Timestamp::from_millis(T + 60_000),
            },
            deadline,
        ),
    ] {
        let mut written = Vec::new();
        encode(&entry.clone().into(), &mut written);
        assert_eq!(written, expected);
        assert_eq!(decode(&mut written.as_slice()).expect("decodes"), entry);
        for cut in 0..written.len() {
            assert_eq!(decode(&mut &written[..cut]), None, "cut at {cut}");
        }
    }
    for (step, run) in [
        (None, None),
        (None, Some(0)),
        (None, Some(31_622_401)),
        (Some(0), None),
        (Some(86_401), Some(60)),
    ] {
        let written = bytes_of(step, run);
        assert_eq!(decode(&mut written.as_slice()), None, "{step:?} {run:?}");
    }
    assert!(decode(&mut bytes_of(None, Some(1)).as_slice()).is_some());
}

/// Kind 1 folds only the fields it encodes: a put's run timeout is its kind 23's, so a put folds
/// the same as built and as decoded.
#[test]
fn a_put_folds_only_what_kind_1_encodes() {
    let put = Entry::FunctionPut(Definition {
        run_timeout_seconds: Some(60),
        step_timeout_seconds: None,
        ..definition()
    });
    let mut written = Vec::new();
    encode(&put.clone().into(), &mut written);
    let mut rest = written.as_slice();
    let decoded = decode(&mut rest).expect("decodes");
    assert!(
        rest.is_empty(),
        "kind 1 leaves no bytes, a timeout's among them"
    );
    let timeout_after = |entries: &[Stored]| {
        let mut s = Store::default();
        fold(&mut s.tables, entries, Timestamp::from_millis(T), &key(1)).unwrap();
        let function = s.tables.function("charge").unwrap().expect("put");
        function.definition.run_timeout_seconds
    };
    assert_eq!(timeout_after(&[put.clone().into()]), None, "as built");
    assert_eq!(timeout_after(&[decoded]), None, "as decoded");
    let timeouts = Entry::FunctionTimeouts {
        function: "charge".into(),
        step: None,
        run: Some(60),
    };
    assert_eq!(timeout_after(&[put.into(), timeouts.into()]), Some(60));
}

/// D169: a function's timeouts follow the put of that function, and a deadline the creation or
/// the fork (D177) of that run, in the same record, or the record is not one this format writes.
#[test]
fn a_timeout_or_deadline_is_paired_with_what_it_adds_to() {
    use ironflowx_execution::companions_paired;
    let run: RunId = "0190b5f0-0000-7000-8000-000000000123".parse().unwrap();
    let other: RunId = "0190b5f0-0000-7000-8000-000000000124".parse().unwrap();
    let put = |name: &str| Entry::FunctionPut(named_fn(name, &[]));
    let timeouts = |name: &str| Entry::FunctionTimeouts {
        function: name.into(),
        step: None,
        run: Some(60),
    };
    let created = |run| Entry::RunCreated {
        run,
        sequence: 1,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Input(b"null".to_vec()),
    };
    let deadline = |run| Entry::RunDeadline {
        run,
        deadline: Timestamp::from_millis(T),
    };
    let forked = |run| {
        Entry::RunForked(ironflowx_execution::RunForked {
            run,
            sequence: 2,
            function: "charge".into(),
            code: "v1".into(),
            source: ironflowx_execution::ForkSource {
                run_id: other,
                step: 1,
            },
            origins: Vec::new(),
        })
    };
    let paired = |entries: Vec<Entry>| {
        companions_paired(&entries.into_iter().map(Stored::from).collect::<Vec<_>>())
    };
    assert!(paired(vec![put("charge"), timeouts("charge")]));
    assert!(paired(vec![created(run), deadline(run), created(other)]));
    assert!(paired(vec![forked(run), deadline(run)]), "a fork's (D177)");
    assert!(!paired(vec![timeouts("charge")]), "alone");
    assert!(
        !paired(vec![put("refund"), timeouts("charge")]),
        "another function"
    );
    assert!(
        !paired(vec![put("charge"), created(run), timeouts("charge")]),
        "not right after"
    );
    assert!(!paired(vec![deadline(run)]), "alone");
    assert!(!paired(vec![created(other), deadline(run)]), "another run");
    assert!(!paired(vec![forked(other), deadline(run)]), "another fork");
    assert!(
        !paired(vec![created(run), put("charge"), deadline(run)]),
        "not right after"
    );
    let began = |run, position| Entry::StepBegan {
        run,
        position,
        name: "pay".into(),
        once: false,
        input: None,
        execution: 1,
    };
    let step_deadline = |run, position| Entry::StepDeadline {
        run,
        position,
        deadline: Timestamp::from_millis(T),
    };
    assert!(paired(vec![began(run, 1), step_deadline(run, 1)]));
    assert!(!paired(vec![step_deadline(run, 1)]), "alone");
    assert!(
        !paired(vec![began(run, 1), step_deadline(run, 2)]),
        "another position"
    );
    assert!(
        !paired(vec![began(other, 1), step_deadline(run, 1)]),
        "another run"
    );
}

// ---- Step timeouts (#361) ----

const STEP_TIMED_OUT: &str = "ironflowx.step_timed_out";

/// "charge" with a step timeout of `seconds` and `max_attempts`, a run of it started and claimed
/// by key 1 with the default lease at `T`, and its step 1 "pay" begun: the store and the lease.
fn timed_step(seconds: u32, max_attempts: Option<u32>) -> (Store, String) {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let d = Definition {
        step_timeout_seconds: Some(seconds),
        max_attempts,
        ..definition()
    };
    put_def(&mut s, d).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let Outcome::Claimed(Some(claim)) = s.outcome(claim(&["charge@v1"]), &key(1)).unwrap() else {
        panic!("a claim");
    };
    let lease = claim.lease.to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    (s, lease)
}

fn begin_timed(lease: &str, timeout_seconds: Option<u32>) -> Command {
    let Command::BeginStep {
        lease,
        position,
        name,
        once,
        input,
        sleep_seconds,
        sleep_until,
        ..
    } = begin(lease, 1, "pay")
    else {
        unreachable!()
    };
    Command::BeginStep {
        lease,
        position,
        name,
        once,
        input,
        sleep_seconds,
        sleep_until,
        timeout_seconds,
    }
}

fn at(millis: i64) -> Option<Timestamp> {
    Some(Timestamp::from_millis(millis))
}

/// The open step's deadline as `GetRun` reads it: the tables keep it with the step.
fn step_deadline(s: &Store) -> Option<Timestamp> {
    get_run(&s.tables, &the_run(s).id.to_string())
        .unwrap()
        .step_deadline
}

/// TMR-026 in the rules (T9): the lower of the function's and the begin's timeout applies, from
/// the begin's event time; 0 or absent is none, and past 86,400 is `Invalid`. A deadline is a
/// `StepDeadline` right after its `StepBegan`, which `GetRun` and the journal show; a begin again
/// by the same execution answers the same deadline and appends nothing.
#[test]
fn a_begin_takes_the_lower_timeout_and_writes_its_deadline() {
    for (function, begin, applied) in [
        (Some(30), Some(10), Some(10)),
        (Some(30), Some(60), Some(30)),
        (None, Some(60), Some(60)),
        (Some(30), Some(0), Some(30)),
        (None, Some(0), None),
        (None, None, None),
    ] {
        let mut s = Store {
            time: T,
            ..Store::default()
        };
        let d = Definition {
            step_timeout_seconds: function,
            ..definition()
        };
        put_def(&mut s, d).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
        s.time += 1_000;
        let deadline = applied.map(|a| Timestamp::from_millis(s.time + i64::from(a) * 1_000));
        let (outcome, entries, _) = s
            .run_cmd(begin_timed(&lease, begin), &key(1))
            .unwrap()
            .into_parts();
        let case = format!("{function:?} {begin:?}");
        assert_eq!(
            outcome,
            Outcome::StepBegun(Begun::Run {
                attempt: 1,
                timeout_at: deadline,
            }),
            "{case}"
        );
        let id = the_run(&s).id;
        let mut expected = vec![Entry::StepBegan {
            run: id,
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            execution: 1,
        }];
        expected.extend(deadline.map(|deadline| Entry::StepDeadline {
            run: id,
            position: 1,
            deadline,
        }));
        // A begin renews the lease too, after its companion: 10 s from the begin.
        expected.push(Entry::LeaseRenewed {
            run: id,
            lease_until: Timestamp::from_millis(s.time + 10_000),
        });
        assert_eq!(entries, expected, "{case}");
        assert_eq!(step_deadline(&s), deadline, "{case}");
        let began = journal(&s).into_iter().find_map(|e| match e.kind {
            JournalKind::StepBegan { deadline, .. } => Some(deadline),
            _ => None,
        });
        assert_eq!(began, Some(deadline), "{case}");
        let Reason::Leased { step_deadline, .. } = explain_at(&s, &id.to_string(), s.time).reason
        else {
            panic!("{case}: leased");
        };
        assert_eq!(step_deadline, deadline, "{case}: explained");
        assert_replays(&s);
        s.time += 1_000;
        let (again, entries, _) = s
            .run_cmd(begin_timed(&lease, Some(1)), &key(1))
            .unwrap()
            .into_parts();
        assert_eq!((again, entries), (outcome, Vec::new()), "{case} again");
    }
    let mut s = Store::default();
    let too_long = Definition {
        step_timeout_seconds: Some(86_401),
        ..definition()
    };
    let e = put_def(&mut s, too_long).unwrap_err();
    assert_eq!(
        (e.kind(), e.message()),
        (
            ErrorKind::Invalid,
            "step_timeout_seconds is 1 to 86400, or 0 for none"
        )
    );
    let (mut s, lease) = timed_step(30, None);
    let e = s.outcome(begin_timed(&lease, Some(86_401)), &key(1));
    let e = e.unwrap_err();
    assert_eq!(
        (e.kind(), e.message()),
        (
            ErrorKind::Invalid,
            "timeout_seconds is 1 to 86400, or 0 for none"
        )
    );
    // The largest of each, alone, is taken: the begin's event time plus a day.
    for (function, own) in [(Some(86_400), None), (None, Some(86_400))] {
        let mut s = Store {
            time: T,
            ..Store::default()
        };
        let d = Definition {
            step_timeout_seconds: function,
            ..definition()
        };
        put_def(&mut s, d).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
        let begun = s.outcome(begin_timed(&lease, own), &key(1)).unwrap();
        let run = Outcome::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: at(T + 86_400_000),
        });
        assert_eq!(begun, run, "{function:?}, {own:?}");
    }
}

/// RUN-12: a step timeout's entries at step 1, their largest there (each digit more in the
/// position adds a byte), a 256-byte name held in the step and quoted in the message, where a
/// combining accent (U+0301, 2 bytes) escapes to `\u{301}`, 7 bytes, the widest escape for its
/// length; a quote doubles, and a longer character escapes to at most 9 bytes from 3 or 4. A
/// retried timeout writes one `RetryScheduled`, a final one a `StepFailed` and a `Released`.
/// Each is measured at a 13-digit time, `T`, and at a 14-digit one, a byte more each.
/// architecture.md quotes all four as step-1 measurements, beside its own bound on a fire of 500.
#[test]
fn a_step_timeouts_entry_at_its_largest() {
    const T14: i64 = 10_000_000_000_000;
    for (begun, max_attempts, size) in [
        (T, 3, 1_306),
        (T, 1, 1_342),
        (T14, 3, 1_307),
        (T14, 1, 1_343),
    ] {
        let mut s = Store {
            time: begun,
            ..Store::default()
        };
        let d = Definition {
            step_timeout_seconds: Some(30),
            max_attempts: Some(max_attempts),
            ..definition()
        };
        put_def(&mut s, d).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
        let name = "\u{301}".repeat(128);
        s.outcome(begin(&lease, 1, &name), &key(1)).unwrap();
        s.time = begun + 30_000;
        let (_, entries, _) = fire(&mut s, 500).into_parts();
        assert!(
            matches!(
                (max_attempts, entries.as_slice()),
                (3, [Entry::RetryScheduled { .. }])
                    | (1, [Entry::StepFailed { .. }, Entry::Released { .. }])
            ),
            "{entries:?}"
        );
        let mut bytes = Vec::new();
        for entry in entries {
            encode(&entry.into(), &mut bytes);
        }
        assert_eq!(
            bytes.len(),
            size,
            "the entries of {max_attempts} attempts begun at {begun}, before the record's framing"
        );
    }
}

/// A run that ends with a timed step open takes the step's stored deadline with it. Every failing
/// end folds through `RunFailed`; three are tried here: a body's final failure, the tenth lost
/// lease and the run timeout (a successful `CompleteRun` refuses an open step). The journal keeps
/// the begin's deadline, and no step deadline is left to fire.
#[test]
fn a_run_that_ends_takes_its_open_steps_deadline() {
    for end in ["body", "lost leases", "run timeout"] {
        let mut s = Store {
            time: T,
            ..Store::default()
        };
        let d = Definition {
            step_timeout_seconds: Some(30),
            run_timeout_seconds: (end == "run timeout").then_some(10),
            ..definition()
        };
        put_def(&mut s, d).unwrap();
        s.outcome(start(), &key(1)).unwrap();
        let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
        s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
        let id = the_run(&s).id;
        assert_eq!(step_deadline(&s), at(T + 30_000), "{end}: timed");
        match end {
            "body" => {
                s.outcome(fail_body(&lease, true), &key(1)).unwrap();
            }
            "lost leases" => {
                for _ in 0..10 {
                    s.time += 60_000;
                    claim_10(&mut s, &key(2));
                }
            }
            _ => {
                s.time = T + 10_000;
                fire(&mut s, 500);
            }
        }
        assert_eq!(the_run(&s).status, Status::Failed, "{end}");
        let step = &s.tables.steps[&(id.to_string(), 1)];
        assert_eq!(
            (step.output.is_none(), step.error.is_none(), step.deadline),
            (true, true, None),
            "{end}: the open step's deadline left with the run"
        );
        let began = journal(&s).into_iter().find_map(|e| match e.kind {
            JournalKind::StepBegan { deadline, .. } => Some(deadline),
            _ => None,
        });
        assert_eq!(began, Some(at(T + 30_000)), "{end}: the journal keeps it");
        assert_replays(&s);
    }
}

/// T9, RUN-9, TMR-020: a step past its effective deadline, and not before, fails that attempt
/// with `ironflowx.step_timed_out`, writing a retry, which counts one attempt as a reported
/// failure does: the next execution's begin answers attempt 2. The execution ends timed out.
#[test]
fn a_step_timeout_counts_one_attempt_at_its_deadline() {
    let (mut s, _) = timed_step(30, Some(3));
    s.time = T + 29_999;
    let (outcome, entries, _) = fire(&mut s, 500).into_parts();
    assert_eq!(
        (outcome, entries),
        (
            Outcome::Fired {
                fired: 0,
                next_due: at(T + 30_000),
            },
            Vec::new()
        )
    );
    s.time = T + 30_000;
    let before = the_run(&s);
    let (outcome, entries, events) = fire(&mut s, 500).into_parts();
    assert_eq!(
        outcome,
        Outcome::Fired {
            fired: 1,
            next_due: None,
        }
    );
    let error = RunError {
        code: Some(STEP_TIMED_OUT.into()),
        message: format!(
            "step 1 \"pay\" passed its deadline, {} ms after the epoch",
            T + 30_000
        ),
        step: Some(StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    let [
        Entry::RetryScheduled {
            run,
            error: e,
            due_at,
        },
    ] = entries.as_slice()
    else {
        panic!("{entries:?}");
    };
    assert_eq!((*run, e), (before.id, &error));
    assert!(events.is_empty(), "a retry ends nothing");
    let after = the_run(&s);
    assert_eq!(
        (
            after.status,
            after.due_at,
            after.timed_out,
            step_deadline(&s)
        ),
        (Status::Queued, Some(*due_at), true, None)
    );
    assert_replays(&s);
    let failed = journal(&s).into_iter().find_map(|e| match e.kind {
        JournalKind::StepFailed { attempt, .. } => Some(attempt),
        _ => None,
    });
    assert_eq!(failed, Some(1), "the journal counts it");
    s.time = due_at.as_millis();
    let next = claim_10(&mut s, &key(2))
        .expect("the retry is due")
        .to_string();
    let begun = s.outcome(begin(&next, 1, "pay"), &key(2)).unwrap();
    assert_eq!(
        begun,
        Outcome::StepBegun(Begun::Run {
            attempt: 2,
            timeout_at: at(s.time + 30_000),
        })
    );
    s.time += 30_000;
    assert!(
        fire(&mut s, 500).into_parts().1.len() == 1,
        "the second begin times out too"
    );
    let attempts: Vec<u32> = journal(&s)
        .into_iter()
        .filter_map(|e| match e.kind {
            JournalKind::StepFailed { attempt, .. } => Some(attempt),
            _ => None,
        })
        .collect();
    assert_eq!(attempts, [1, 2]);
    // The third is the policy's last: it fails for good, queuing the run due now (review round 3).
    s.time = the_run(&s).due_at.expect("the second retry").as_millis();
    let last = claim_10(&mut s, &key(3)).expect("due").to_string();
    s.outcome(begin(&last, 1, "pay"), &key(3)).unwrap();
    s.time += 30_000;
    let id = the_run(&s).id;
    let entries = fire(&mut s, 500).into_parts().1;
    assert!(
        matches!(
            entries.as_slice(),
            [Entry::StepFailed { run, position: 1, .. }, Entry::Released { run: released }]
                if *run == id && *released == id
        ),
        "{entries:?}"
    );
    assert_eq!(
        (the_run(&s).status, the_run(&s).due_at),
        (Status::Queued, at(s.time))
    );
    let attempts: Vec<u32> = journal(&s)
        .into_iter()
        .filter_map(|e| match e.kind {
            JournalKind::StepFailed { attempt, .. } => Some(attempt),
            _ => None,
        })
        .collect();
    assert_eq!(attempts, [1, 2, 3]);
}

/// T9: from the start the effective deadline is the later of the deadline and the open time plus
/// the execution's lease length, the claim's own rule.
#[test]
fn a_step_timeout_waits_one_lease_length_after_the_open() {
    let (mut s, _) = timed_step(30, None);
    // The claim asked for the default lease, 60 seconds; the engine opened 90 s after the begin.
    s.opened = T + 90_000;
    s.time = T + 149_999;
    let (outcome, entries, _) = fire(&mut s, 500).into_parts();
    let waiting = Outcome::Fired {
        fired: 0,
        next_due: at(T + 150_000),
    };
    assert_eq!((outcome, entries), (waiting, Vec::new()));
    s.time = T + 150_000;
    assert_eq!(fire(&mut s, 500).into_parts().1.len(), 1);
    assert!(the_run(&s).timed_out);
}

/// TMR-022, TMR-027 in the rules: a step reported before the fire counts, and a deadline stops
/// counting once its execution ends: the fire then finds nothing due.
#[test]
fn a_step_reported_or_released_before_the_fire_counts() {
    let nothing = Outcome::Fired {
        fired: 0,
        next_due: None,
    };
    let (mut s, lease) = timed_step(30, None);
    s.time = T + 31_000;
    let completed = s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    assert_eq!(
        completed,
        Outcome::StepCompleted {
            output: b"1".to_vec()
        }
    );
    assert_eq!(step_deadline(&s), None);
    let (outcome, entries, _) = fire(&mut s, 500).into_parts();
    assert_eq!((outcome, entries), (nothing.clone(), Vec::new()));
    let (mut s, lease) = timed_step(30, None);
    s.outcome(release(&lease), &key(1)).unwrap();
    s.time = T + 60_000;
    let (outcome, entries, _) = fire(&mut s, 500).into_parts();
    assert_eq!((outcome, entries), (nothing, Vec::new()));
}

/// TMR-3: after a retried timeout, every call of the timed-out execution answers `Conflict`,
/// "this execution timed out", never a retry or a due time, and changes nothing: the read store
/// and the log are as they were.
#[test]
fn a_timed_out_executions_calls_change_nothing() {
    let (mut s, lease) = timed_step(30, Some(3));
    s.time = T + 30_000;
    fire(&mut s, 500);
    s.time += 1_000;
    let seen = (
        s.tables.runs.clone(),
        s.tables.steps.clone(),
        s.tables.journals.clone(),
        s.log.clone(),
    );
    let calls = [
        ("FailStep", fail_step(&lease, 1, "declined", false)),
        ("FailRun", fail_body(&lease, false)),
        ("ReleaseRun", release(&lease)),
        ("CompleteStep", complete_step(&lease, 1, b"1")),
        (
            "CompleteRun",
            Command::Complete {
                lease: lease.clone(),
                steps: 1,
                output: None,
            },
        ),
        ("BeginStep", begin(&lease, 1, "pay")),
    ];
    for (name, cmd) in calls {
        let e = s.outcome(cmd, &key(1)).unwrap_err();
        assert_eq!(
            (e.kind(), e.message()),
            (ErrorKind::Conflict, "this execution timed out"),
            "{name}"
        );
    }
    let Outcome::Renewed(beat) = s.outcome(heartbeat(&[&lease]), &key(1)).unwrap() else {
        panic!("a heartbeat answers renewals");
    };
    let [Err(e)] = beat.as_slice() else {
        panic!("{beat:?}");
    };
    assert_eq!(e.message(), "this execution timed out");
    let now = (
        s.tables.runs.clone(),
        s.tables.steps.clone(),
        s.tables.journals.clone(),
        s.log.clone(),
    );
    assert!(seen == now, "a timed-out execution changed the store");
}

/// TMR-3 with an outcome on record: a timed-out execution's repeat of a step it completed answers
/// that step's recorded output, as any repeat does, and changes nothing; only a call that would
/// write is refused as timed out.
#[test]
fn a_timed_out_executions_repeat_answers_the_recorded_outcome() {
    let (mut s, lease) = timed_step(30, Some(3));
    s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
    s.time += 1_000;
    s.outcome(begin(&lease, 2, "ship"), &key(1)).unwrap();
    s.time += 30_000;
    fire(&mut s, 500);
    assert!(the_run(&s).timed_out);
    let seen = |s: &Store| {
        (
            s.tables.runs.clone(),
            s.tables.steps.clone(),
            s.tables.journals.clone(),
            s.log.clone(),
        )
    };
    let before = seen(&s);
    for (name, cmd) in [
        ("CompleteStep", complete_step(&lease, 1, b"2")),
        ("FailStep", fail_step(&lease, 1, "declined", false)),
    ] {
        let (outcome, entries, _) = s.run_cmd(cmd, &key(1)).unwrap().into_parts();
        assert_eq!(
            (outcome, entries),
            (
                Outcome::StepCompleted {
                    output: b"1".to_vec()
                },
                Vec::new()
            ),
            "{name}"
        );
    }
    assert!(before == seen(&s), "a repeat changed the store");
}
/// The next claim clears the timed-out mark: the new execution's calls answer as usual, and the
/// old one is superseded, not timed out.
#[test]
fn the_next_claim_clears_the_timed_out_mark() {
    let (mut s, old) = timed_step(30, Some(3));
    s.time = T + 30_000;
    fire(&mut s, 500);
    s.time = the_run(&s).due_at.unwrap().as_millis();
    let lease = claim_10(&mut s, &key(2)).expect("due").to_string();
    assert!(!the_run(&s).timed_out);
    let begun = s.outcome(begin(&lease, 1, "pay"), &key(2)).unwrap();
    assert!(
        matches!(begun, Outcome::StepBegun(Begun::Run { attempt: 2, .. })),
        "{begun:?}"
    );
    let completed = s.outcome(complete_step(&lease, 1, b"1"), &key(2)).unwrap();
    assert_eq!(
        completed,
        Outcome::StepCompleted {
            output: b"1".to_vec()
        }
    );
    let e = s.outcome(release(&old), &key(1)).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Conflict);
    assert_ne!(e.message(), "this execution timed out", "superseded");
    let end = Command::Complete {
        lease,
        steps: 1,
        output: None,
    };
    let ended = s.outcome(end, &key(2)).unwrap();
    assert!(matches!(
        ended,
        Outcome::RunEnded(RunEnd {
            status: Status::Completed,
            ..
        })
    ));
    assert_replays(&s);
}

/// TMR-034 in the rules: a step of a run whose run deadline has passed is not due; the run timeout
/// fires alone.
#[test]
fn a_step_behind_its_runs_deadline_is_not_due() {
    let mut s = Store {
        time: T,
        ..Store::default()
    };
    let d = Definition {
        step_timeout_seconds: Some(30),
        run_timeout_seconds: Some(30),
        ..definition()
    };
    put_def(&mut s, d).unwrap();
    s.outcome(start(), &key(1)).unwrap();
    let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
    s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
    s.time = T + 31_000;
    let (_, entries, _) = fire(&mut s, 500).into_parts();
    let [Entry::RunFailed(failed)] = entries.as_slice() else {
        panic!("the run timeout alone: {entries:?}");
    };
    assert_eq!(
        failed.error().code.as_deref(),
        Some("ironflowx.run_timed_out")
    );
}

/// The step timeout's error, at the deadline `T + 30 s`.
fn step_timed_out_error() -> RunError {
    RunError {
        code: Some(STEP_TIMED_OUT.into()),
        message: format!(
            "step 1 \"pay\" passed its deadline, {} ms after the epoch",
            T + 30_000
        ),
        step: Some(StepRef {
            position: 1,
            name: "pay".into(),
        }),
    }
}

/// TMR-024 and TMR-025 in the rules (T5): on the last attempt, or for a once step whatever its
/// attempts left, a step timeout is the step's outcome: `StepFailed`, then `Released`, in one
/// record, which counts the attempt; the run is queued, due now, timed out, with no retry and no
/// step deadline left. The next execution's begin answers the recorded failure, writing nothing.
#[test]
fn a_final_step_timeout_is_the_steps_outcome() {
    for case in ["last attempt", "once"] {
        let mut s = if case == "once" {
            let mut s = Store {
                time: T,
                ..Store::default()
            };
            let d = Definition {
                step_timeout_seconds: Some(30),
                max_attempts: Some(5),
                ..definition()
            };
            put_def(&mut s, d).unwrap();
            s.outcome(start(), &key(1)).unwrap();
            let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
            s.outcome(begin_with(&lease, 1, "pay", true, None), &key(1))
                .unwrap();
            s
        } else {
            timed_step(30, Some(1)).0
        };
        s.time = T + 29_999;
        assert!(fire(&mut s, 500).into_parts().1.is_empty(), "{case}: early");
        s.time = T + 30_000;
        let id = the_run(&s).id;
        let (outcome, entries, events) = fire(&mut s, 500).into_parts();
        assert_eq!(
            outcome,
            Outcome::Fired {
                fired: 1,
                next_due: None
            },
            "{case}"
        );
        let error = step_timed_out_error();
        assert_eq!(
            entries,
            [
                Entry::StepFailed {
                    run: id,
                    position: 1,
                    error: error.clone(),
                },
                Entry::Released { run: id },
            ],
            "{case}"
        );
        assert!(events.is_empty(), "{case}: the run has not ended");
        let run = the_run(&s);
        assert_eq!(
            (
                run.status,
                run.due_at,
                run.retry,
                run.timed_out,
                run.error.as_ref(),
                step_deadline(&s)
            ),
            (
                Status::Queued,
                at(T + 30_000),
                None,
                true,
                Some(&error),
                None
            ),
            "{case}"
        );
        let step = &s.tables.steps[&(id.to_string(), 1)];
        assert_eq!(
            (step.error.as_ref(), step.failures),
            (Some(&error), 1),
            "{case}"
        );
        let rows: Vec<_> = journal(&s)
            .into_iter()
            .filter_map(|e| match e.kind {
                JournalKind::StepFailed {
                    attempt, due_at, ..
                } => Some(format!("step_failed {attempt} {due_at:?}")),
                JournalKind::Released { .. } => Some("released".into()),
                _ => None,
            })
            .collect();
        assert_eq!(rows, ["step_failed 1 None", "released"], "{case}: journal");
        assert_replays(&s);
        let next = claim_10(&mut s, &key(2)).expect("due now").to_string();
        assert!(!the_run(&s).timed_out, "{case}: the claim clears the mark");
        let before = s.log.len();
        let begun = s.outcome(begin(&next, 1, "pay"), &key(2)).unwrap();
        assert_eq!(
            begun,
            Outcome::StepBegun(Begun::Failed { error }),
            "{case}: the code sees it"
        );
        assert_eq!(
            s.log.len(),
            before,
            "{case}: a recorded step writes nothing"
        );
        assert!(
            fire(&mut s, 500).into_parts().1.is_empty(),
            "{case}: nothing left due"
        );
    }
}

/// TMR-1 at both edges, for a retried and a final timeout alike: a step timeout fires at its
/// effective deadline and not one millisecond before, with the deadline later than the open time
/// plus the lease length (the deadline, `T + 30 s`), and with it earlier (an open at `T + 90 s`
/// with the default 60 s lease: `T + 150 s`).
#[test]
fn a_step_timeout_fires_at_its_effective_deadline_not_before() {
    for (attempts, kind) in [(Some(3), "retried"), (Some(1), "final")] {
        for (opened, effective) in [(0, T + 30_000), (T + 90_000, T + 150_000)] {
            let case = format!("{kind}, effective at {effective}");
            let (mut s, _) = timed_step(30, attempts);
            s.opened = opened;
            s.time = effective - 1;
            let (outcome, entries, _) = fire(&mut s, 500).into_parts();
            let waiting = Outcome::Fired {
                fired: 0,
                next_due: at(effective),
            };
            assert_eq!((outcome, entries), (waiting, Vec::new()), "{case}");
            s.time = effective;
            let (outcome, entries, _) = fire(&mut s, 500).into_parts();
            let fired = Outcome::Fired {
                fired: 1,
                next_due: None,
            };
            assert_eq!(outcome, fired, "{case}");
            assert!(
                matches!(
                    (kind, entries.as_slice()),
                    ("retried", [Entry::RetryScheduled { .. }])
                        | ("final", [Entry::StepFailed { .. }, Entry::Released { .. }])
                ),
                "{case}: {entries:?}"
            );
            assert!(the_run(&s).timed_out, "{case}");
        }
    }
}

/// TMR-3, the table test: each call of the execution a timeout ended, after each kind of timeout,
/// answers as architecture.md's "After a step timeout" and "After a run timeout" say, compared
/// whole (the ended run, the recorded error, the refusal's message and hint), and changes nothing,
/// the read store and the log compared before and after. Each run has step 1 completed and step 2
/// open, which a step timeout ends. For a step timeout, before and after the next claim, which
/// supersedes the execution; for a run timeout, the ended-run answers, and no claim takes the run.
/// None reads as accepted, and none answers `retry` or `due_at`.
#[test]
fn every_call_after_each_kind_of_timeout() {
    type Answer = Result<Outcome, Refusal>;
    let refused =
        |message: &str, hint: &str| -> Answer { Err(Refusal::conflict(message).with_hint(hint)) };
    let timed_out = refused(
        "this execution timed out",
        "this execution timed out: stop working on this run",
    );
    let superseded = refused(
        "the lease is not the run's current execution",
        "this execution was superseded: stop working on this run",
    );
    let over = refused("the execution is over", "this execution is over");
    // Step 2 "ship" is the one a step timeout ends, begun at `T`.
    let failed: Answer = Ok(Outcome::StepFailed {
        error: RunError {
            code: Some(STEP_TIMED_OUT.into()),
            message: format!(
                "step 2 \"ship\" passed its deadline, {} ms after the epoch",
                T + 30_000
            ),
            step: Some(StepRef {
                position: 2,
                name: "ship".into(),
            }),
        },
    });
    let completed: Answer = Ok(Outcome::StepCompleted {
        output: b"1".to_vec(),
    });
    // The heartbeat's one lease, refused as the call would be.
    let beat =
        |a: &Answer| -> Answer { Ok(Outcome::Renewed(vec![a.clone().map(|_| unreachable!())])) };
    let calls = |lease: &str| {
        [
            ("BeginStep", begin(lease, 1, "pay")),
            // Not the recorded output, so the answer cannot be an echo (review round 4).
            ("CompleteStep", complete_step(lease, 1, b"2")),
            ("FailStep", fail_step(lease, 1, "declined", false)),
            ("CompleteStep 2", complete_step(lease, 2, b"2")),
            ("FailStep 2", fail_step(lease, 2, "declined", false)),
            (
                "CompleteRun",
                Command::Complete {
                    lease: lease.to_owned(),
                    steps: 1,
                    output: None,
                },
            ),
            ("FailRun", fail_body(lease, false)),
            ("ReleaseRun", release(lease)),
            ("Heartbeat", heartbeat(&[lease])),
        ]
    };
    let seen = |s: &Store| {
        (
            s.tables.runs.clone(),
            s.tables.steps.clone(),
            s.tables.journals.clone(),
            s.log.clone(),
        )
    };
    let all = |a: &Answer| {
        let mut row = vec![a.clone(); 8];
        row.push(beat(a));
        row
    };
    for (kind, phase) in [
        ("retried", "before the claim"),
        ("retried", "after the claim"),
        ("final", "before the claim"),
        ("final", "after the claim"),
        ("run", "ended"),
    ] {
        let (mut s, lease) = if kind == "run" {
            let mut s = Store {
                time: T,
                ..Store::default()
            };
            let d = Definition {
                step_timeout_seconds: Some(60),
                run_timeout_seconds: Some(30),
                ..definition()
            };
            put_def(&mut s, d).unwrap();
            s.outcome(start(), &key(1)).unwrap();
            let lease = claim_10(&mut s, &key(1)).unwrap().to_string();
            s.outcome(begin(&lease, 1, "pay"), &key(1)).unwrap();
            s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
            s.outcome(begin(&lease, 2, "ship"), &key(1)).unwrap();
            (s, lease)
        } else {
            let (mut s, lease) = timed_step(30, Some(if kind == "retried" { 3 } else { 1 }));
            s.outcome(complete_step(&lease, 1, b"1"), &key(1)).unwrap();
            s.outcome(begin(&lease, 2, "ship"), &key(1)).unwrap();
            (s, lease)
        };
        s.time = T + 30_000;
        assert!(!fire(&mut s, 500).into_parts().1.is_empty(), "{kind}");
        s.time += 1_000;
        if phase == "after the claim" {
            s.time = s.time.max(the_run(&s).due_at.unwrap().as_millis());
            claim_10(&mut s, &key(2)).expect("the next claim");
        }
        let expected = match (kind, phase) {
            (kind, "before the claim") => {
                let mut row = all(&timed_out);
                // Step 1, recorded earlier, answers its outcome; step 2, after a final timeout,
                // its recorded failure.
                row[1] = completed.clone();
                row[2] = completed.clone();
                if kind == "final" {
                    row[3] = failed.clone();
                    row[4] = failed.clone();
                }
                row
            }
            ("run", _) => {
                let end = RunEnd {
                    run: the_run(&s).id,
                    status: Status::Failed,
                    error: Some(RunError {
                        code: Some("ironflowx.run_timed_out".into()),
                        message: format!(
                            "the run passed its deadline, {} ms after the epoch",
                            T + 30_000
                        ),
                        step: None,
                    }),
                };
                let ended: Answer = Ok(Outcome::RunEnded(end.clone()));
                vec![
                    Ok(Outcome::StepBegun(Begun::Ended(end))),
                    completed.clone(),
                    completed.clone(),
                    over.clone(),
                    over.clone(),
                    ended.clone(),
                    ended,
                    over.clone(),
                    beat(&over),
                ]
            }
            _ => all(&superseded),
        };
        let before = seen(&s);
        let names = calls(&lease).map(|(name, _)| name);
        let answers: Vec<(&str, Answer)> = calls(&lease)
            .into_iter()
            .map(|(name, cmd)| (name, s.outcome(cmd, &key(1))))
            .collect();
        assert_eq!(
            answers,
            names.into_iter().zip(expected).collect::<Vec<_>>(),
            "{kind}, {phase}"
        );
        assert!(
            before == seen(&s),
            "{kind}, {phase}: a call changed the store"
        );
        if kind == "run" {
            s.time += 60_000;
            assert_eq!(
                claim_10(&mut s, &key(2)),
                None,
                "no claim takes an ended run"
            );
        }
    }
}
