//! RUN-1–11 through the real writer, log, and read store.
//!
//! The scenarios supply the expected step and fence outcomes. The model keeps creation order,
//! due times, lease ownership, recorded outcomes and counts. Only opaque IDs come from replies.
//! It predicts claim order by sorting candidates and checks the writer's record boundaries after
//! close. Each case compares queries against the model and again after deleting read.db.
//!
//! Coverage:
//! - PutFunction: new, replaced, unchanged. StartRun: unkeyed, new key, duplicate, conflict,
//!   invalid input, missing function, and a start key shared with an emit. Emit: new, duplicate,
//!   rejected batch item, multiple triggers, trigger replacement, whole event in claim.
//! - Claim: empty, wrong pair, due and lapsed, order ties, backwards clock, repeated opens,
//!   tenth loss ending one run while the same claim takes another.
//! - Fence: malformed/unknown lease, stale number, foreign owner, stale plus foreign,
//!   request-only Invalid first, and a lapsed lease still current. Each lease command is used.
//! - Steps: new, same execution, ordinary reopen, once unknown, byte-exact replay of output
//!   or failure, wrong name, gap, zero, next while open and the 1,001st step.
//! - CompleteStep and FailStep: absent, open in another execution, replay, current open.
//!   FailStep retries or records a final failure (explicit, once, or exhausted).
//! - Complete: too many/few, last open, success. FailRun: body retry, final, exhausted,
//!   named recorded failure, no recorded failure, malformed report.
//! - Execution over: every lease command after release, step retry, body retry, relabel and end,
//!   including recorded outcomes and retry/release replies. Heartbeat checks mixed items.
//! - Fork and relabel (0.5): of runs in every state, from any step, to any label, refused and
//!   not, in the walk; a relabel an explanation suggests, after a claim, a renewal or neither.
//! - Sleep (0.6): of random length, by `sleep_seconds` or by a `sleep_until` ahead, in the walk,
//!   woken by a later claim after clock steps of random length, and forked and relabelled while it
//!   sleeps or once it completed; a `sleep_until` that has passed, which completes at once; sleeps
//!   refused for their range or their step fields; and a sleep begun again, once due, with another
//!   duration, a `sleep_until`, or no sleep field. After every command, TMR-5 on every run: no
//!   execution holds a sleeping run, no claim takes it before its due time, and a sleep completes
//!   once; TMR-6: a due time once set did not move; and a fork carries a completed sleep as null.
//! - Run timeouts (0.6): the walk's puts set, change and drop the function's run timeout, so its
//!   puts, relabels and forks meet runs with a deadline. After every command, TMR-6 from the
//!   store's reads: no run's deadline moved, and a run new since the last check, a fork among
//!   them, has its creation's time plus its function's run timeout then.
//!   A refused sleep and a repeated begin of a sleep append nothing.
//! - Every timer together (0.6, #364): `timers` meets sleeps, run and step timeouts, fires with a
//!   random limit and reopens, half rebuilding read.db; the walk reopens too. After every command,
//!   each run's last step, its deadline included, as the model holds it, and after a fire whose
//!   batch is not full, no step timeout left due (TMR-2).
//!
//! After each command the model checks every run, not only the one the command touched: `GetRun`,
//! its journal replayed (OPR-1), two explanations at one time (OPR-4), and each `next` the model
//! predicts, which must be exactly the explanation's and which `decide` must not refuse (OPR-5).

use std::collections::{BTreeMap, HashMap};

use ironflowx_core::limits::{MAX_FUNCTION_NAME_BYTES, MAX_STEPS};
use ironflowx_core::{Clock, Lease, RunId, SequencedTime};
use ironflowx_execution::{
    Begun, Claim, Command, Definition, ExecutionView, Explanation, FireLimit, Function,
    JournalKind, ListedError, Origin, Outcome as Answer, RetryTarget, Run, RunEnd, RunError,
    RunSummary, Status, Step, StepRef,
};

use crate::{Committed, Refusal};

use super::*;

mod checks;
mod scenarios;

const OWNERS: [&str; 3] = ["model-a", "model-b", "model-c"];
const LEASE_MS: i64 = 10_000;
const TIMED_OUT: &str = "ironflowx.run_timed_out";
const STEP_TIMED_OUT: &str = "ironflowx.step_timed_out";
const UNKNOWN_LEASE: &str = "019a9f3e-7c2b-7d41-8a3e-5f6b7c8d9e0f.1";

fn time(ms: i64) -> Timestamp {
    Timestamp::from_millis(ms)
}

fn plus(at: Timestamp, ms: i64) -> Timestamp {
    time(at.as_millis() + ms)
}

fn actor(who: usize) -> SubmitAs {
    SubmitAs::embedder(OWNERS[who]).unwrap()
}

fn attributed(who: usize) -> Emitter {
    actor(who).into()
}

fn attributed_name(owner: &str) -> Emitter {
    SubmitAs::embedder(owner).unwrap().into()
}

struct Seed(u64);

impl Seed {
    fn pick(&mut self, n: u64) -> u64 {
        // SplitMix64, as in the crash test.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    fn bytes(&mut self) -> Vec<u8> {
        format!(
            " {{ \"z\" : {}, \"a\" : \"\\u00e9\" }}\n",
            self.pick(u64::MAX)
        )
        .into_bytes()
    }
}

struct Replay(u64);

impl Drop for Replay {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("replay with RUN_MODEL_SEED={} RUN_MODEL_CASES=1", self.0);
        }
    }
}

// A record resulting from one submission. The execution entry kinds are the on-disk contract
// (D112); event IDs and fields are checked alongside them to prove atomicity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    FunctionPut = 1,
    RunCreated = 2,
    Claimed = 3,
    StepBegan = 4,
    StepCompleted = 5,
    RunCompleted = 6,
    LeaseRenewed = 7,
    LeaseLost = 8,
    Released = 9,
    RunFailed = 10,
    RunTriggered = 11,
    StepFailed = 12,
    RunFailedAtStep = 13,
    StepFailedWithoutCode = 14,
    RunFailedWithoutCode = 15,
    RetryScheduled = 16,
    BodyFailureReported = 17,
    StepFailureReported = 18,
    StartKey = 19,
    RunForked = 21,
    RunRelabelled = 22,
    FunctionTimeouts = 23,
    RunDeadline = 24,
    StepDeadline = 25,
    SleepScheduled = 26,
}

#[derive(Debug, PartialEq, Eq)]
struct Recorded {
    time: Timestamp,
    by: Emitter,
    kinds: Vec<u8>,
    events: Vec<Event>,
}

struct Model {
    env: EnvRef,
    ledger: Ledger,
    clock: ManualClock,
    last: Timestamp,
    opened: Timestamp,
    /// Every open's time, the first included, for TMR-1's effective step deadlines, each with the
    /// last journal rowid before it: two in one millisecond are told apart by what they follow.
    opens: Vec<(Timestamp, i64)>,
    /// The runs a begin gave a step deadline, which TMR-1 and TMR-3 check in the store.
    timed: std::collections::HashSet<RunId>,
    functions: BTreeMap<String, Function>,
    runs: Vec<Run>,
    steps: HashMap<(RunId, u32), Step>,
    /// Sleeps that completed as they began, which record no due time, and their forks' copies.
    passed: std::collections::HashSet<(RunId, u32)>,
    keys: BTreeMap<String, RunId>,
    events: Vec<Event>,
    records: Vec<Recorded>,
    /// Each run's journal as the last sweep read it, with the cursor `GetRunJournal` gave after
    /// each full page. A sweep rereads a journal from the start of its last full page, and the
    /// whole of it from page one when the run has ended or the journal reaches a new page, so the
    /// step limit's 1,000 steps are not each read whole. A reopen forgets the cursors and keeps
    /// the entries, so the first read after it, from page one, must find each entry it had.
    journals: std::cell::RefCell<HashMap<RunId, Journal>>,
    /// Each run's deadline as the store held it when a check first read the run (TMR-6). A
    /// reopen keeps them.
    deadlines: std::cell::RefCell<HashMap<RunId, Option<Timestamp>>>,
    /// The fork requests `send_nexts` has sent.
    sent: std::collections::HashSet<String>,
    /// The store's applied records, model time and open time of the last sweep: a sweep with all
    /// three unchanged would read the same state at the same times. The count is the store's, so
    /// a refused command a defect commits gets its own sweep.
    swept: std::cell::Cell<Option<(u64, Timestamp, Timestamp)>>,
    dir: tempfile::TempDir,
}

impl Model {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let clock = clock();
        let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
        Self {
            dir,
            env,
            ledger,
            clock,
            last: time(T),
            opened: time(T),
            opens: vec![(time(T), 0)],
            timed: std::collections::HashSet::new(),
            functions: BTreeMap::new(),
            runs: Vec::new(),
            steps: HashMap::new(),
            passed: std::collections::HashSet::new(),
            keys: BTreeMap::new(),
            events: Vec::new(),
            records: Vec::new(),
            sent: std::collections::HashSet::new(),
            journals: std::cell::RefCell::new(HashMap::new()),
            deadlines: std::cell::RefCell::new(HashMap::new()),
            swept: std::cell::Cell::new(None),
        }
    }

    fn now(&self) -> Timestamp {
        self.clock.now().max(self.last)
    }

    fn committed(&mut self, who: usize, kinds: &[Kind], events: Vec<Event>) {
        self.last = self.now();
        self.events.extend(events.iter().cloned());
        self.records.push(Recorded {
            time: self.last,
            by: attributed(who),
            kinds: kinds.iter().map(|kind| *kind as u8).collect(),
            events,
        });
    }

    async fn send(&self, who: usize, cmd: Command) -> Result<Answer, Refusal> {
        match self
            .ledger
            .submit(Submission::Execution(cmd.clone()), actor(who))
            .await
        {
            Ok(Committed {
                outcome: Outcome::Execution(answer),
            }) => Ok(answer),
            Err(SubmitError::Refused(refusal)) => Err(refusal),
            other => panic!("model {cmd:?} by {who} answered {other:?}"),
        }
    }

    async fn refused(&self, who: usize, cmd: Command, kind: ErrorKind, hint: Option<&str>) {
        let result = self.send(who, cmd.clone()).await;
        let observed = result.as_ref().err().map(|r| (r.kind(), r.hint()));
        assert_eq!(observed, Some((kind, hint)), "RUN-1 {cmd:?}: {result:?}");
        self.settle().await;
    }

    /// Every run again after a command that committed nothing, once the fold has caught up: the
    /// clock may have moved since the last command.
    async fn settle(&self) {
        let first = self.runs.first().map(|run| run.id.to_string());
        if let Some(id) = first {
            let expected = self.expected_read(&self.runs[0]).await;
            assert_eq!(self.ledger.get_run(&id).await.as_ref(), Ok(&expected));
            self.sweep();
        }
    }

    /// A refusal with its stable reason as well (D134).
    async fn refused_for(
        &self,
        who: usize,
        cmd: Command,
        expected: (ErrorKind, Option<&str>, &str),
    ) {
        let result = self.send(who, cmd.clone()).await;
        let observed = result
            .as_ref()
            .err()
            .map(|r| (r.kind(), r.hint(), r.reason()));
        let (kind, hint, reason) = expected;
        assert_eq!(
            observed,
            Some((kind, hint, Some(reason))),
            "the refusal of {cmd:?}: {result:?}"
        );
        self.settle().await;
    }

    async fn invalid(&self, who: usize, cmd: Command) {
        self.refused(who, cmd, ErrorKind::Invalid, None).await;
    }

    async fn over(&self, who: usize, cmd: Command) {
        self.refused(who, cmd, ErrorKind::Conflict, OVER).await;
    }

    async fn answered(&self, who: usize, cmd: Command, expected: Answer) {
        assert_eq!(self.send(who, cmd.clone()).await, Ok(expected), "{cmd:?}");
        // An answer that committed nothing leaves the model as it was, at a time the clock may
        // have moved to: sweep now, as after every command. One that committed is swept once its
        // caller has recorded it.
        if let Some(run) = self.runs.first() {
            // A read waits for the fold to apply every write acknowledged before it.
            self.ledger.get_run(&run.id.to_string()).await.unwrap();
            let applied = crate::store::applied(&self.ledger.store.lock().unwrap()).unwrap();
            if self.swept.get().map(|(swept, ..)| swept) == Some(applied) {
                self.sweep();
            }
        }
    }

    async fn put(&mut self, def: Definition) {
        let (changed, function) = match self.functions.get(&def.name) {
            Some(old) if old.definition == def => (false, old.clone()),
            _ => (
                true,
                Function {
                    definition: def.clone(),
                    put_at: self.now(),
                    put_by: attributed(0),
                },
            ),
        };
        self.answered(
            0,
            Command::PutFunction(def.clone()),
            Answer::FunctionPut {
                function: function.clone(),
                changed,
            },
        )
        .await;
        if changed {
            let name = def.name.clone();
            self.functions.insert(def.name, function);
            if def.run_timeout_seconds.is_some() || def.step_timeout_seconds.is_some() {
                self.committed(0, &[Kind::FunctionPut, Kind::FunctionTimeouts], vec![]);
            } else {
                self.committed(0, &[Kind::FunctionPut], vec![]);
            }
            // A put moves no run, but can change every waiting run's explanation and `next`s.
            let read = self.ledger.get_function(&name).await;
            assert_eq!(read.as_ref(), Ok(&self.functions[&name]));
            self.sweep();
        } else {
            self.settle().await;
        }
    }

    /// A new run of `function`, with the deadline its run timeout gives: its kinds, the
    /// `RunDeadline` after the creation of `created` when it has one.
    fn created(
        &mut self,
        id: RunId,
        function: &str,
        origin: Origin,
        who: usize,
        created: Kind,
    ) -> Vec<Kind> {
        let deadline = self.functions[function]
            .definition
            .run_timeout_seconds
            .map(|seconds| plus(self.now(), i64::from(seconds) * 1_000));
        assert!(
            self.runs.iter().all(|r| r.id != id),
            "RUN-6 duplicate run ID"
        );
        self.runs.push(Run {
            forked_from: None,
            id,
            sequence: u64::try_from(self.runs.len()).unwrap() + 1,
            function: function.to_owned(),
            code: self.functions[function].definition.code.clone(),
            status: Status::Queued,
            origin,
            created_at: self.now(),
            created_by: attributed(who),
            due_at: Some(self.now()),
            execution: 0,
            lease_until: None,
            lease_seconds: 0,
            claimed_by: None,
            lost_leases: 0,
            body_failures: 0,
            retry: None,
            steps: 0,
            step: None,
            output: None,
            error: None,
            ended_at: None,
            relabelled: false,
            timed_out: false,
            deadline,
            step_deadline: None,
            // Not modelled: `GetRun` is checked against the count of its journal's entries.
            journal_length: 0,
        });
        let mut kinds = vec![created];
        kinds.extend(deadline.map(|_| Kind::RunDeadline));
        kinds
    }

    async fn start(&mut self, function: &str, input: &[u8], key: Option<&str>) -> RunId {
        let cmd = start_with(function, Some(input), key);
        if let Some(&run) = key.and_then(|key| self.keys.get(key)) {
            self.answered(
                0,
                cmd,
                Answer::RunStarted {
                    run,
                    duplicate: true,
                },
            )
            .await;
            return run;
        }
        let result = self.send(0, cmd).await;
        let Ok(Answer::RunStarted {
            run,
            duplicate: false,
        }) = result
        else {
            panic!("new StartRun answered {result:?}");
        };
        let mut kinds = self.created(
            run,
            function,
            Origin::Input(input.to_vec()),
            0,
            Kind::RunCreated,
        );
        if let Some(key) = key {
            self.keys.insert(key.into(), run);
            kinds.push(Kind::StartKey);
        }
        self.committed(0, &kinds, vec![]);
        self.check_run(run).await;
        run
    }

    /// A fork of `source`, with `key` when given: a key a start or a fork of the source's
    /// function holds answers that run, and appends nothing (D102). `code` is the function's when
    /// `None`. A `from_step` out of range, or past a step with no outcome, is refused: `None`.
    /// Whatever it answers, the source's run reads the same, and its journal gains one `ForkTo`
    /// entry only if a new run was made (OPR-6).
    async fn fork(
        &mut self,
        who: usize,
        source: RunId,
        from_step: u32,
        code: Option<&str>,
        key: Option<&str>,
    ) -> Option<RunId> {
        let parent = self.run(source).clone();
        let text = source.to_string();
        let run_before = self.ledger.get_run(&text).await;
        let mut journal = super::whole_journal(&self.ledger, &text, 200).await;
        let cmd = Command::Fork {
            run_id: text.clone(),
            from_step,
            code: code.map(str::to_owned),
            idempotency_key: key.map(str::to_owned),
        };
        let missing = (1..from_step).find(|&position| {
            position > parent.steps
                || self
                    .steps
                    .get(&(source, position))
                    .is_none_or(|step| step.output.is_none() && step.error.is_none())
        });
        let mut answered = None;
        let made = if !(1..=MAX_STEPS + 1).contains(&from_step) {
            let refusal = (ErrorKind::Invalid, None, "from_step_out_of_range");
            self.refused_for(who, cmd, refusal).await;
            None
        } else if let Some(position) = missing {
            let hint = format!("fork from step {position} or earlier");
            let refusal = (
                ErrorKind::Invalid,
                Some(hint.as_str()),
                "steps_not_recorded",
            );
            self.refused_for(who, cmd, refusal).await;
            None
        } else if key
            .and_then(|key| self.keys.get(key))
            .is_some_and(|&run| self.run(run).function != parent.function)
        {
            let reason = "idempotency_key_other_function";
            let refusal = (ErrorKind::Conflict, Some("use another key"), reason);
            self.refused_for(who, cmd, refusal).await;
            None
        } else if let Some(&run) = key.and_then(|key| self.keys.get(key)) {
            let duplicate = Answer::RunStarted {
                run,
                duplicate: true,
            };
            self.answered(who, cmd, duplicate).await;
            answered = Some(run);
            None
        } else {
            Some(self.forked(who, &parent, cmd, from_step, code, key).await)
        };
        // But its journal length, which its one entry raises.
        let grown = u32::from(made.is_some());
        assert_eq!(
            self.ledger.get_run(&text).await,
            run_before.map(|run| Run {
                journal_length: run.journal_length + grown,
                ..run
            }),
            "OPR-6 a fork changes nothing of its source's run but its journal length",
        );
        if let Some(run) = made {
            journal.push(JournalEntry {
                number: u32::try_from(journal.len()).unwrap() + 1,
                at: self.last,
                by: attributed(who),
                kind: JournalKind::ForkTo {
                    run,
                    step: from_step,
                },
            });
        }
        assert_eq!(
            super::whole_journal(&self.ledger, &text, 200).await,
            journal,
            "OPR-6 a fork adds one entry to its source's journal, a refused one none",
        );
        if let Some(run) = made {
            self.check_run(run).await;
        } else {
            self.settle().await;
        }
        made.or(answered)
    }

    async fn forked(
        &mut self,
        who: usize,
        parent: &Run,
        cmd: Command,
        from_step: u32,
        code: Option<&str>,
        key: Option<&str>,
    ) -> RunId {
        let answer = self.send(who, cmd).await.unwrap();
        let Answer::RunStarted {
            run,
            duplicate: false,
        } = answer
        else {
            panic!("Fork answered {answer:?}");
        };
        let code = code.map_or_else(
            || self.functions[&parent.function].definition.code.clone(),
            str::to_owned,
        );
        // A fork is a new run: a fresh deadline from the function's run timeout now (T6).
        let mut kinds = self.created(
            run,
            &parent.function,
            parent.origin.clone(),
            who,
            Kind::RunForked,
        );
        let child = self.run_mut(run);
        child.code = code;
        child.forked_from = Some(ironflowx_execution::ForkSource {
            run_id: parent.id,
            step: from_step,
        });
        child.steps = from_step - 1;
        for position in 1..from_step {
            let original = self.steps[&(parent.id, position)].clone();
            self.steps.insert((run, position), original);
            if self.passed.contains(&(parent.id, position)) {
                self.passed.insert((run, position));
            }
        }
        if let Some(key) = key {
            self.keys.insert(key.into(), run);
            kinds.push(Kind::StartKey);
        }
        self.committed(who, &kinds, vec![]);
        run
    }

    /// `RelabelRun`, sent and checked against the model.
    async fn relabel(&mut self, who: usize, run: RunId, code: &str, if_unheld: bool) {
        let cmd = relabel_cmd(run, code, if_unheld);
        let result = self.send(who, cmd).await;
        self.relabelled(who, run, code, if_unheld, result).await;
    }

    /// Checks a relabel's `result` against the rules in their order (architecture.md,
    /// "Relabel") and applies it to the model.
    async fn relabelled(
        &mut self,
        who: usize,
        id: RunId,
        code: &str,
        if_unheld: bool,
        result: Result<Answer, Refusal>,
    ) {
        let before = self.run(id).clone();
        let now = self.now();
        let label = (1..=MAX_FUNCTION_NAME_BYTES).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        let ended = before.status == Status::Running;
        let held = ended && Self::due(&before, self.opened) > Some(now);
        if if_unheld && held {
            // OPR-13: whatever the relabel answered, the execution that held the run goes on.
            self.holder_goes_on(&before).await;
        }
        let refusal = if !label {
            Some((ErrorKind::Invalid, None, None))
        } else if matches!(before.status, Status::Completed | Status::Failed) {
            let hint = Some("this run has ended: fork it");
            Some((ErrorKind::Conflict, hint, Some("run_ended")))
        } else if before.code != code && if_unheld && held {
            let hint = Some("an execution holds this run");
            Some((ErrorKind::Conflict, hint, Some("run_held")))
        } else {
            None
        };
        if refusal.is_some() {
            let observed = result
                .as_ref()
                .err()
                .map(|r| (r.kind(), r.hint(), r.reason()));
            assert_eq!(observed, refusal, "RUN-2/OPR-13 relabel: {result:?}");
            self.settle().await;
            return;
        }
        if before.code == code {
            let unchanged = Answer::Relabelled {
                run: self.expected_read(&before).await,
                changed: false,
            };
            assert_eq!(result, Ok(unchanged), "relabel to the same label");
            self.settle().await;
            return;
        }
        let run = self.run_mut(id);
        run.code = code.to_owned();
        run.lost_leases = 0;
        if ended {
            run.status = Status::Queued;
            run.due_at = Some(now);
            run.lease_until = None;
            run.relabelled = true;
            self.end_execution(id);
        }
        let after = self.run(id).clone();
        // Its journal as read now holds the relabel's entry, which the answer counts.
        let after = self.expected_read(&after).await;
        let changed = Answer::Relabelled {
            run: after,
            changed: true,
        };
        assert_eq!(result, Ok(changed), "RUN-7/9 OPR-8 relabel");
        self.committed(who, &[Kind::RunRelabelled], vec![]);
        self.check_run(id).await;
    }

    /// The execution that holds `run` (as it was) heartbeats: it must be renewed, not refused.
    async fn holder_goes_on(&mut self, run: &Run) {
        let who = OWNERS
            .iter()
            .position(|owner| run.claimed_by == Some(attributed_name(owner)))
            .unwrap();
        let lease = Lease {
            run: run.id,
            execution: run.execution,
        };
        let beat = self.send(who, heartbeat(&[&lease.to_string()])).await;
        assert!(
            matches!(&beat, Ok(Answer::Renewed(r)) if r.iter().all(Result::is_ok)),
            "OPR-13 an execution that held the run is refused after the relabel: {beat:?}",
        );
        let deadline = plus(self.now(), i64::from(run.lease_seconds) * 1_000);
        assert_eq!(beat, Ok(Answer::Renewed(vec![Ok(deadline)])));
        self.renew(&lease);
        self.committed(who, &[Kind::LeaseRenewed], vec![]);
        self.check_run(run.id).await;
    }

    /// The `next`s the model expects of a run's explanation at `now`: the relabel to its
    /// function's label, `if_unheld`, for a run a claim may take on another label (O17), and the
    /// fork of a failed run, from `fork_from` (D161). Its runs' journals stay far from the
    /// engine's reserve, so neither is ever left out for room (D188).
    fn nexts(&self, run: &Run, now: Timestamp) -> Vec<(&'static str, String, Command)> {
        if run.status == Status::Failed {
            let from_step = self.fork_from(run);
            let request = format!(r#"{{"run_id":"{}","from_step":{from_step}}}"#, run.id);
            let cmd = Command::Fork {
                run_id: run.id.to_string(),
                from_step,
                code: None,
                idempotency_key: None,
            };
            return vec![("ForkRun", request, cmd)];
        }
        let claimable = Self::due(run, self.opened).is_some_and(|due| due <= now);
        let code = &self.functions[&run.function].definition.code;
        if claimable && *code != run.code {
            let request = format!(
                r#"{{"run_id":"{}","code":"{code}","if_unheld":true}}"#,
                run.id
            );
            vec![("RelabelRun", request, relabel_cmd(run.id, code, true))]
        } else {
            Vec::new()
        }
    }

    /// The step a failed run's fork starts at: 1 after too many steps, else the step its error
    /// names, else its last step if that has no outcome, else the one after its last.
    fn fork_from(&self, run: &Run) -> u32 {
        let error = run.error.as_ref().unwrap();
        if error.code.as_deref() == Some("ironflowx.too_many_steps") {
            return 1;
        }
        if let Some(step) = &error.step {
            return step.position;
        }
        let n = run.steps;
        let open = n > 0 && {
            let step = &self.steps[&(run.id, n)];
            step.output.is_none() && step.error.is_none()
        };
        if open { n } else { n + 1 }
    }

    /// Sends every `next` of every run's explanation, which `sweep` found to be the model's, and
    /// checks the answer against the model, which refuses none (OPR-5).
    async fn send_nexts(&mut self) {
        let ids: Vec<_> = self.runs.iter().map(|run| run.id).collect();
        for id in ids {
            let (explanation, now) = self.ledger.explain(&id.to_string()).await.unwrap();
            // Before any is sent: what is sent is the model's command, so the explanation's own
            // nexts, scopes and effects included, are checked here.
            self.settle().await;
            self.as_swept(id, &explanation, now);
            let expected = self.nexts(self.run(id), self.now());
            assert_eq!(
                explanation
                    .next
                    .iter()
                    .map(|next| (next.operation, next.request.as_str()))
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|(operation, request, _)| (*operation, request.as_str()))
                    .collect::<Vec<_>>(),
                "OPR-5 the nexts ExplainRun answers for sequence {}",
                self.run(id).sequence,
            );
            for (_, request, cmd) in expected {
                // A failed run offers the same fork every time it is explained: each fork is sent
                // once. A relabel moves its run, so one offered again is offered anew.
                if matches!(cmd, Command::Fork { .. }) && !self.sent.insert(request) {
                    continue;
                }
                match &cmd {
                    Command::Relabel {
                        code, if_unheld, ..
                    } => {
                        let result = self.send(0, cmd.clone()).await;
                        self.relabelled(0, id, code, *if_unheld, result).await;
                    }
                    Command::Fork { from_step, .. } => {
                        self.fork(0, id, *from_step, None, None).await;
                    }
                    other => panic!("no model for the next {other:?}"),
                }
            }
        }
    }

    /// The run a command touched, through the ledger's reads, then every run (`sweep`).
    async fn check_run(&self, id: RunId) {
        // A read waits for the fold; TMR-5 is checked first, so a broken sleep fails it, not the
        // comparison with the model.
        self.ledger.get_run(&id.to_string()).await.unwrap();
        self.sleeps_hold(id);
        self.timeouts_hold();
        self.deadlines_hold();
        assert_eq!(
            self.ledger.get_run(&id.to_string()).await,
            Ok(self.expected_read(self.run(id)).await),
            "RUN-7/8/9/10/11 GetRun of sequence {}",
            self.run(id).sequence,
        );
        // The read above waited for the fold, so the store holds every commit.
        self.sweep();
        let explained = self.ledger.explain(&id.to_string()).await;
        assert_eq!(
            self.ledger.explain(&id.to_string()).await,
            explained,
            "OPR-4 two explanations at one time agree",
        );
        let (explanation, now) = explained.unwrap();
        self.as_swept(id, &explanation, now);
    }

    /// `ExplainRun`'s answer is the rule's at its time, which the sweep checked whole: reason,
    /// facts, `next`s, their scopes and effects (OPR-4, OPR-5), at the model's time: one of a stale
    /// time could answer as the rule did then.
    fn as_swept(&self, id: RunId, explanation: &Explanation, now: Timestamp) {
        assert_eq!(now, self.now(), "OPR-4 an explanation's now is the model's");
        let conn = self.ledger.store.lock().unwrap();
        let (at, open) = (
            SequencedTime::from_event_clock(now),
            SequencedTime::from_event_clock(self.opened),
        );
        let checked = ironflowx_execution::explain(&ReadStore(&conn), &id.to_string(), at, open);
        assert_eq!(
            Some(explanation),
            checked.ok().as_ref(),
            "OPR-4/5 ExplainRun of sequence {} answers as the swept explanation",
            self.run(id).sequence,
        );
    }

    /// Every run, in one read of the store at the model's time: `GetRun`, its journal replayed,
    /// two explanations, their reason, and their `next`s, each decided but not committed.
    fn sweep(&self) {
        use ironflowx_execution::{Draws, Error, decide, explain, get_run, replay};

        let conn = self.ledger.store.lock().unwrap();
        let applied = crate::store::applied(&conn).unwrap();
        let mark = Some((applied, self.now(), self.opened));
        if self.swept.replace(mark) == mark {
            return;
        }
        let view = ReadStore(&conn);
        // After every command, before what compares with the model (TMR-1, TMR-3).
        self.steps_time_out_in_time(&view);
        let now = self.now();
        let (at, open) = (
            SequencedTime::from_event_clock(now),
            SequencedTime::from_event_clock(self.opened),
        );
        let fresh: RunId = UNKNOWN_LEASE[..36].parse().unwrap();
        for run in &self.runs {
            let run = &self.expected(run);
            let (id, sequence) = (run.id.to_string(), run.sequence);
            self.sleeps_kept(&view, run);
            self.deadline_kept(&view, run.id, sequence);
            // Each run's last step as the model holds it, after every command, before any claim:
            // so an execution's end, whichever way, clears its open step's deadline (D175, D178).
            if run.steps > 0 {
                let position = run.steps;
                assert_eq!(
                    Some(&view.step(run.id, position).unwrap()),
                    self.steps.get(&(run.id, position)),
                    "D175/D178 step {position} of sequence {sequence}, its last, as the model holds it",
                );
            }
            times_out_once(&conn, &view, run.id, sequence);
            let found = get_run(&view, &id).ok();
            let mut journals = self.journals.borrow_mut();
            let journal = journals.entry(run.id).or_default();
            let whole = run.ended_at.is_some();
            if journal.reread(&view, run.id, whole, sequence) && !whole {
                journal.reread(&view, run.id, true, sequence);
            }
            // Its journal length is the count of the entries read, numbered from 1 with no gap.
            let run = &Run {
                journal_length: u32::try_from(journal.entries.len()).unwrap(),
                ..run.clone()
            };
            assert_eq!(found.as_ref(), Some(run), "GetRun of sequence {sequence}");
            let replayed = replay(run.id, journal.entries.iter().cloned()).unwrap();
            completes_once(&journal.entries, sequence, |at| {
                self.passed.contains(&(run.id, at))
            });
            // OPR-1: each begin carries the due time the model holds for its step, none but a
            // sleep's, and a sleep's begin no deadline; replay alone would take a sleep's due time
            // from the release that follows.
            for e in &journal.entries {
                let JournalKind::StepBegan {
                    position,
                    sleep_until,
                    deadline,
                    ..
                } = &e.kind
                else {
                    continue;
                };
                let expected = self.steps[&(run.id, *position)].sleep_until;
                assert_eq!(
                    (
                        *sleep_until,
                        deadline.filter(|_| self.is_sleep((run.id, *position)))
                    ),
                    (expected, None),
                    "OPR-1 the journal of sequence {sequence} begins step {position} as the model \
                     holds it: its due time, and no deadline on a sleep",
                );
            }
            drop(journals);
            holds_no_sleep(&view, run, sequence);
            // No entry holds the sequence, which replay leaves 0, or a renewed deadline.
            assert_eq!(
                Run {
                    lease_until: run.lease_until,
                    ..replayed
                },
                Run {
                    sequence: 0,
                    ..run.clone()
                },
                "OPR-1 the journal of sequence {sequence} replays to its GetRun",
            );
            let explanation = explain(&view, &id, at, open).unwrap();
            assert_eq!(
                explain(&view, &id, at, open).unwrap(),
                explanation,
                "OPR-4 two explanations of sequence {sequence} at one time agree",
            );
            let due = Self::due(run, self.opened);
            let expected = match run.status {
                Status::Queued if due <= Some(now) => "waiting_for_claim",
                Status::Queued if run.retry.is_none() => "sleeping",
                Status::Queued => "retry_delay",
                Status::Running if due <= Some(now) => "lease_lapsed",
                Status::Running => "leased",
                Status::Completed => "completed",
                Status::Failed => "failed",
            };
            assert_eq!(
                explanation.reason.as_str(),
                expected,
                "OPR-4 sequence {sequence} is explained as a claim would find it",
            );
            // A passed deadline that has not fired is a fact, not a reason (T11).
            assert_eq!(
                explanation.deadline, run.deadline,
                "T11 the explanation of sequence {sequence}, {expected}, shows its deadline",
            );
            let nexts = self.nexts(run, now);
            assert!(
                explanation
                    .next
                    .iter()
                    .all(|next| next.scope == ironflowx_core::Scope::Write),
                "OPR-5 each next of sequence {sequence} needs write",
            );
            assert_eq!(
                explanation
                    .next
                    .iter()
                    .map(|next| (next.operation, next.request.as_str()))
                    .collect::<Vec<_>>(),
                nexts
                    .iter()
                    .map(|(operation, request, _)| (*operation, request.as_str()))
                    .collect::<Vec<_>>(),
                "OPR-5 the nexts of sequence {sequence}",
            );
            for (_, request, cmd) in &nexts {
                let draws = Draws {
                    run_ids: &mut std::iter::once(fresh),
                    retry_jitter: &mut std::iter::empty(),
                };
                let decided = decide(&view, cmd, &attributed(0), at, open, draws);
                if let Err(Error::Refused(refusal)) = &decided {
                    panic!("OPR-5 a next of sequence {sequence} is refused: {request} {refusal:?}");
                }
                assert!(decided.is_ok(), "the store failed");
            }
        }
    }

    fn run(&self, id: RunId) -> &Run {
        self.runs.iter().find(|run| run.id == id).unwrap()
    }

    fn run_mut(&mut self, id: RunId) -> &mut Run {
        self.runs.iter_mut().find(|run| run.id == id).unwrap()
    }

    /// `run` as `GetRun` reads it: with the open step's deadline while the execution that began
    /// it holds the run.
    fn expected(&self, run: &Run) -> Run {
        let open = (run.status == Status::Running && run.step.is_some())
            .then(|| &self.steps[&(run.id, run.steps)])
            .filter(|step| step.execution == run.execution);
        Run {
            step_deadline: open.and_then(|step| step.deadline),
            ..run.clone()
        }
    }

    /// `run` as `GetRun` reads it, with the journal length its journal's entries count: those
    /// the sweep read and checked, and the pages after them, read once the fold is done.
    async fn expected_read(&self, run: &Run) -> Run {
        self.ledger.get_run(&run.id.to_string()).await.unwrap();
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        let kept = self
            .journals
            .borrow()
            .get(&run.id)
            .and_then(|j| j.pages.last().cloned());
        let (mut count, mut cursor) = kept.map_or((0, None), |(count, next)| (count, Some(next)));
        loop {
            let (page, next) = journal_page(&view, run.id, cursor.as_deref());
            count += page.len();
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Run {
            journal_length: u32::try_from(count).unwrap(),
            ..self.expected(run)
        }
    }

    /// The open step of `run` a fire may time out, and its effective deadline: begun with a
    /// deadline by the execution that holds the run, once or on its last attempt included, of a
    /// run whose run deadline has not passed by `now`.
    fn step_due(&self, run: &Run, now: Timestamp) -> Option<(u32, Timestamp)> {
        let passed = run.deadline.is_some_and(|deadline| deadline <= now);
        if run.status != Status::Running || run.step.is_none() || passed {
            return None;
        }
        let step = &self.steps[&(run.id, run.steps)];
        let deadline = step.deadline?;
        let lease = plus(self.opened, i64::from(run.lease_seconds) * 1_000);
        (step.execution == run.execution).then_some((run.steps, deadline.max(lease)))
    }

    fn renew(&mut self, lease: &Lease) {
        let period = i64::from(self.run(lease.run).lease_seconds) * 1_000;
        let deadline = plus(self.now(), period);
        self.run_mut(lease.run).lease_until = Some(deadline);
    }

    fn due(run: &Run, opened: Timestamp) -> Option<Timestamp> {
        match run.status {
            Status::Queued => run.due_at,
            Status::Running => Some(
                run.lease_until
                    .unwrap()
                    .max(plus(opened, i64::from(run.lease_seconds) * 1_000)),
            ),
            Status::Completed | Status::Failed => None,
        }
    }

    async fn claim(&mut self, who: usize, pairs: &[&str]) -> Option<Lease> {
        self.claim_with(who, pairs, 10).await
    }

    async fn claim_with(&mut self, who: usize, pairs: &[&str], seconds: u32) -> Option<Lease> {
        // When each run may be claimed, before the claim moves any: a sleeping run's due time is
        // its sleep's.
        let dues: HashMap<RunId, Option<Timestamp>> = self
            .runs
            .iter()
            .map(|run| (run.id, Self::due(run, self.opened)))
            .collect();
        let mut ready: Vec<_> = self
            .runs
            .iter()
            .filter_map(|run| {
                let due = Self::due(run, self.opened)?;
                (due <= self.now()
                    && pairs.contains(&format!("{}@{}", run.function, run.code).as_str()))
                .then_some((due, run.sequence, run.id))
            })
            .collect();
        ready.sort_unstable_by_key(|&(due, sequence, _)| (due, sequence));
        let mut kinds = Vec::new();
        let mut ends = Vec::new();
        let mut expected = None;
        for (_, _, id) in ready {
            if self.run(id).status == Status::Running {
                let run = self.run_mut(id);
                run.lost_leases += 1;
                kinds.push(Kind::LeaseLost);
                if run.lost_leases == 10 {
                    let error = run_error(
                        Some("ironflowx.executor_lost"),
                        "the run lost 10 leases in a row without progress",
                        None,
                    );
                    self.end(id, Status::Failed, Some(error));
                    ends.push(id);
                    kinds.push(Kind::RunFailed);
                    continue;
                }
            }
            let now = self.now();
            self.end_execution(id);
            let run = self.run_mut(id);
            run.execution += 1;
            run.status = Status::Running;
            run.due_at = None;
            run.retry = None;
            run.lease_until = Some(plus(now, i64::from(seconds) * 1_000));
            run.lease_seconds = seconds;
            run.claimed_by = Some(attributed(who));
            run.relabelled = false;
            run.timed_out = false;
            kinds.push(Kind::Claimed);
            let run = self.run(id);
            let origin = match &run.origin {
                Origin::Input(bytes) => Origin::Input(bytes.clone()),
                Origin::Event(id) => {
                    Origin::Event(self.events.iter().find(|e| e.id == *id).unwrap().clone())
                }
            };
            expected = Some(Claim {
                lease: Lease {
                    run: id,
                    execution: run.execution,
                },
                function: run.function.clone(),
                code: run.code.clone(),
                origin,
                lease_until: run.lease_until.unwrap(),
                renew_after_seconds: seconds / 3,
            });
            break;
        }
        let result = self
            .send(
                who,
                Command::Claim {
                    functions: pairs.iter().map(|s| (*s).into()).collect(),
                    lease_seconds: Some(seconds),
                    wait_seconds: Some(0),
                },
            )
            .await;
        if let Ok(Answer::Claimed(Some(claim))) = &result {
            let due = dues.get(&claim.lease.run).copied().flatten();
            assert!(
                due.is_some_and(|due| due <= self.now()),
                "TMR-5 a claim took a run due at {due:?} at {:?}",
                self.now(),
            );
        }
        assert_eq!(
            result,
            Ok(Answer::Claimed(expected.clone())),
            "RUN-7/8/9/10 Claim"
        );
        if !kinds.is_empty() {
            self.commit_ends(who, &kinds, &ends).await;
        }
        for id in ends {
            self.check_run(id).await;
        }
        if let Some(claim) = expected {
            self.check_run(claim.lease.run).await;
            Some(claim.lease)
        } else {
            self.settle().await;
            None
        }
    }

    /// The run's execution ends, in any way: its open step's deadline stops counting (D175, D178).
    fn end_execution(&mut self, id: RunId) {
        let last = (id, self.run(id).steps);
        if let Some(open) = self.steps.get_mut(&last).filter(|step| !step.resolved()) {
            open.deadline = None;
        }
    }

    fn end(&mut self, id: RunId, status: Status, error: Option<RunError>) -> RunEnd {
        let now = self.now();
        let run = self.run_mut(id);
        run.status = status;
        run.error = error.clone();
        run.lease_until = None;
        run.ended_at = Some(now);
        self.end_execution(id);
        RunEnd {
            run: id,
            status,
            error,
        }
    }
}

/// TMR-1 and TMR-4 on `id` in the store: a run its run timeout failed failed no earlier than its
/// deadline, its journal ends it once, and one end event names it.
fn times_out_once(conn: &rusqlite::Connection, view: &ReadStore<'_>, id: RunId, sequence: u64) {
    let found = ironflowx_execution::get_run(view, &id.to_string()).unwrap();
    let code = found.error.as_ref().and_then(|error| error.code.as_deref());
    if code != Some(TIMED_OUT) {
        return;
    }
    assert!(
        found.deadline.is_some() && found.ended_at >= found.deadline,
        "TMR-1 sequence {sequence} timed out at {:?}, before its deadline {:?}",
        found.ended_at,
        found.deadline,
    );
    let ends = journal(view, id)
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                JournalKind::Completed { .. } | JournalKind::Failed { .. }
            )
        })
        .count();
    let events: usize = conn
        .query_row(
            "SELECT count(*) FROM events WHERE name IN ('ironflowx.run.completed', \
             'ironflowx.run.failed') AND json_extract(CAST(data AS TEXT), '$.run_id') = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        (ends, events),
        (1, 1),
        "TMR-4 the timed-out run of sequence {sequence} ended once, with one end event",
    );
}

fn run_error(code: Option<&str>, message: &str, step: Option<StepRef>) -> RunError {
    RunError {
        code: code.map(str::to_owned),
        message: message.into(),
        step,
    }
}

/// TMR-5: no execution holds a sleeping run. A run whose last step the store holds as a sleep with
/// no outcome, begun by the run's latest execution, is queued, due at the sleep's due time, with
/// no lease. A later execution has claimed it once due, and completes the sleep.
fn holds_no_sleep(view: &ReadStore<'_>, run: &Run, sequence: u64) {
    // A run timeout may end a sleeping run (TMR-4).
    if run.steps == 0 || run.ended_at.is_some() {
        return;
    }
    let step = view.step(run.id, run.steps).unwrap();
    let found = ironflowx_execution::get_run(view, &run.id.to_string()).unwrap();
    let asleep = step.output.is_none() && step.execution == found.execution;
    if let Some(until) = step.sleep_until.filter(|_| asleep) {
        assert_eq!(
            (found.status, found.due_at, found.lease_until),
            (Status::Queued, Some(until), None),
            "TMR-5 no execution holds the sleeping run of sequence {sequence}",
        );
    }
}

/// TMR-5: a sleep completes once. Each position a run's journal began as a sleep was begun once,
/// as a sleep, and completed at most once, with output null; one `passed`, whose due time had
/// passed as it began, completed exactly once.
fn completes_once(entries: &[JournalEntry], sequence: u64, passed: impl Fn(u32) -> bool) {
    let slept = entries.iter().filter_map(|e| match &e.kind {
        JournalKind::StepBegan {
            position,
            sleep_until,
            deadline,
            ..
        } if (sleep_until.is_some() && deadline.is_none()) || passed(*position) => Some(*position),
        _ => None,
    });
    for at in slept {
        let began = entries
            .iter()
            .filter(|e| matches!(e.kind, JournalKind::StepBegan { position, .. } if position == at))
            .count();
        let completed: Vec<_> = entries
            .iter()
            .filter_map(|e| match &e.kind {
                JournalKind::StepCompleted {
                    position, output, ..
                } if *position == at => Some(output.as_slice()),
                _ => None,
            })
            .collect();
        assert!(
            began == 1
                && (completed == [b"null".as_slice()] || completed.is_empty() && !passed(at)),
            "TMR-5 the sleep at step {at} of sequence {sequence} completes once: \
             {began} begun, completed {completed:?}",
        );
    }
}

fn step_ref(position: u32) -> StepRef {
    StepRef {
        position,
        name: format!("step-{position}"),
    }
}

fn begin(lease: &str, position: u32, once: bool, input: &[u8]) -> Command {
    Command::BeginStep {
        lease: lease.into(),
        position,
        name: step_ref(position).name,
        once,
        input: Some(input.to_vec()),
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    }
}

fn sleep(lease: &str, position: u32, seconds: u32) -> Command {
    Command::BeginStep {
        lease: lease.into(),
        position,
        name: step_ref(position).name,
        once: false,
        input: None,
        sleep_seconds: Some(seconds),
        sleep_until: None,
        timeout_seconds: None,
    }
}

fn sleep_until(lease: &str, position: u32, until: Timestamp) -> Command {
    Command::BeginStep {
        lease: lease.into(),
        position,
        name: step_ref(position).name,
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: Some(until),
        timeout_seconds: None,
    }
}

/// The longest sleep, in seconds, and so how far ahead a `sleep_until` may be.
const MAX_SLEEP_SECONDS: u32 = 31_622_400;

/// A begin of a sleep's step once it is due, picked at random: no sleep field, another duration,
/// a `sleep_until` ahead, or one that has passed. Each answers by the sleep recorded.
fn rebegin(lease: &str, position: u32, now: Timestamp, rng: &mut Seed) -> Command {
    let now = now.as_millis();
    match rng.pick(4) {
        0 => begin(lease, position, false, b"null"),
        1 => sleep(
            lease,
            position,
            1 + u32::try_from(rng.pick(u64::from(MAX_SLEEP_SECONDS))).unwrap(),
        ),
        2 => {
            let ahead = 1 + rng.pick(u64::from(MAX_SLEEP_SECONDS) * 1_000);
            sleep_until(lease, position, time(now + i64::try_from(ahead).unwrap()))
        }
        _ => sleep_until(
            lease,
            position,
            time(now - i64::try_from(rng.pick(60_001)).unwrap()),
        ),
    }
}

/// A sleep the engine refuses before the fence, picked at random, and its reason: out of range,
/// both fields, or with `once` or an input.
fn refused_sleep(
    lease: &str,
    position: u32,
    now: Timestamp,
    rng: &mut Seed,
) -> (Command, &'static str) {
    let far = now.as_millis() + i64::from(MAX_SLEEP_SECONDS) * 1_000;
    let late = time(far + 1 + i64::try_from(rng.pick(1_000)).unwrap());
    let seconds = 1 + u32::try_from(rng.pick(30)).unwrap();
    let a_sleep = |rng: &mut Seed| {
        if rng.pick(2) == 0 {
            sleep(lease, position, seconds)
        } else {
            sleep_until(lease, position, plus(now, i64::from(seconds) * 1_000))
        }
    };
    let out = "sleep_out_of_range";
    let fields = "sleep_with_step_fields";
    match rng.pick(7) {
        0 => (sleep(lease, position, 0), out),
        1 => {
            let over = MAX_SLEEP_SECONDS + 1 + u32::try_from(rng.pick(1_000)).unwrap();
            (sleep(lease, position, over), out)
        }
        2 => (sleep_until(lease, position, late), out),
        3 => {
            let mut both = sleep(lease, position, seconds);
            if let Command::BeginStep { sleep_until, .. } = &mut both {
                *sleep_until = Some(plus(now, 1_000));
            }
            (both, out)
        }
        4 => {
            let mut cmd = a_sleep(rng);
            if let Command::BeginStep { once, .. } = &mut cmd {
                *once = true;
            }
            (cmd, fields)
        }
        // A timeout sent at all: none (0), one in range, or one past it.
        5 => {
            let mut cmd = a_sleep(rng);
            let seconds = [0, 1 + u32::try_from(rng.pick(86_400)).unwrap(), 86_401];
            if let Command::BeginStep {
                timeout_seconds, ..
            } = &mut cmd
            {
                *timeout_seconds = Some(seconds[usize::try_from(rng.pick(3)).unwrap()]);
            }
            (cmd, fields)
        }
        _ => {
            let mut cmd = a_sleep(rng);
            if let Command::BeginStep { input, .. } = &mut cmd {
                *input = Some(rng.bytes());
            }
            (cmd, fields)
        }
    }
}

fn complete_step(lease: &str, position: u32, output: &[u8]) -> Command {
    Command::CompleteStep {
        lease: lease.into(),
        position,
        output: Some(output.to_vec()),
    }
}

fn complete(lease: &str, steps: u32, output: &[u8]) -> Command {
    Command::Complete {
        lease: lease.into(),
        steps,
        output: Some(output.to_vec()),
    }
}

fn relabel_cmd(run: RunId, code: &str, if_unheld: bool) -> Command {
    Command::Relabel {
        run: run.to_string(),
        code: code.into(),
        if_unheld,
    }
}

/// Every entry of a run's journal, page by page, through the rule `GetRunJournal` calls.
fn journal(view: &ReadStore<'_>, run: RunId) -> Vec<JournalEntry> {
    let mut journal = Journal::default();
    journal.pages(view, run, None);
    journal.entries
}

/// A run's journal as read, and after each full page the entry count and the cursor
/// `GetRunJournal` gave.
#[derive(Default)]
struct Journal {
    entries: Vec<JournalEntry>,
    pages: Vec<(usize, String)>,
}

impl Journal {
    /// Reads every page after `cursor`, following the cursors the reader gives, 200 entries to a
    /// page, each number checked to follow the one before from 1 (OPR-2).
    fn pages(&mut self, view: &ReadStore<'_>, run: RunId, mut cursor: Option<String>) {
        let mut followed = false;
        loop {
            let (page, next) = journal_page(view, run, cursor.as_deref());
            // Nothing commits between two pages of one read: a cursor the reader gave leads to an
            // entry, so a full last page carries none (D159). One kept from an earlier read may
            // lead to nothing yet.
            assert!(
                !(followed && page.is_empty()),
                "OPR-14 a journal's next leads to an entry"
            );
            followed = true;
            for entry in page {
                let number = u32::try_from(self.entries.len()).unwrap() + 1;
                assert_eq!(
                    entry.number, number,
                    "OPR-2 journal numbers are dense from 1"
                );
                self.entries.push(entry);
            }
            match next {
                Some(next) => self.pages.push((self.entries.len(), next.clone())),
                None => return,
            }
            cursor = self.pages.last().map(|(_, next)| next.clone());
        }
    }

    /// Reads the journal again, from page one when `whole`, otherwise from its last full page,
    /// checks the entries it had are unchanged, and answers whether it reached a new page.
    fn reread(&mut self, view: &ReadStore<'_>, run: RunId, whole: bool, sequence: u64) -> bool {
        let pages = self.pages.len();
        let from = if whole {
            None
        } else {
            self.pages.last().cloned()
        };
        let (kept, cursor) = from.map_or((0, None), |(count, next)| (count, Some(next)));
        self.pages.retain(|(count, _)| *count <= kept);
        let read = self.entries.split_off(kept);
        self.pages(view, run, cursor);
        let entries = &self.entries;
        assert!(
            entries.len() >= kept + read.len() && entries[kept..kept + read.len()] == read,
            "OPR-2 the journal of sequence {sequence} keeps the entries it had",
        );
        self.pages.len() > pages
    }
}

/// One page of 200 of a run's journal after `cursor`, and the cursor after it.
fn journal_page(
    view: &ReadStore<'_>,
    run: RunId,
    cursor: Option<&str>,
) -> (Vec<JournalEntry>, Option<String>) {
    let token = "00000000000000000000000000000001".parse().unwrap();
    let limit = std::num::NonZeroU32::new(200);
    let read = ironflowx_execution::get_run_journal;
    let page = read(view, token, &run.to_string(), None, limit, cursor).unwrap();
    (page.entries, page.next)
}

fn release(lease: &str) -> Command {
    Command::Release {
        lease: lease.into(),
    }
}

fn heartbeat(leases: &[&str]) -> Command {
    Command::Heartbeat {
        leases: leases.iter().map(|s| (*s).into()).collect(),
    }
}

fn fail_step(lease: &str, position: u32, final_failure: bool) -> Command {
    Command::FailStep {
        lease: lease.into(),
        position,
        code: None,
        message: "step could not finish".into(),
        final_failure,
        retry_after_seconds: Some(3),
    }
}

fn fail_body(lease: &str, final_failure: bool) -> Command {
    Command::FailRun {
        lease: lease.into(),
        failed_step: None,
        code: Some("body".into()),
        message: Some("body could not finish".into()),
        final_failure: Some(final_failure),
        retry_after_seconds: Some(3),
    }
}

fn fail_from_step(lease: &str, position: u32) -> Command {
    Command::FailRun {
        lease: lease.into(),
        failed_step: Some(position),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    }
}

fn def(name: &str, code: &str, triggers: &[&str]) -> Definition {
    Definition {
        name: name.into(),
        code: code.into(),
        triggers: triggers.iter().map(|s| (*s).into()).collect(),
        max_attempts: Some(2),
        first_delay_seconds: Some(1),
        max_delay_seconds: Some(1),
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    }
}

const OVER: Option<&str> = Some("this execution is over");
const TIMED_OUT_HINT: Option<&str> = Some("this execution timed out: stop working on this run");
const STALE: Option<&str> = Some("this execution was superseded: stop working on this run");
const FOREIGN: Option<&str> = Some("another key holds this lease");

impl Model {
    async fn open_step(
        &mut self,
        who: usize,
        lease: &Lease,
        position: u32,
        once: bool,
        input: &[u8],
    ) {
        self.open_step_timed(who, lease, position, once, input, None)
            .await;
    }

    /// As [`Self::open_step`], the begin sending `timeout`.
    async fn open_step_timed(
        &mut self,
        who: usize,
        lease: &Lease,
        position: u32,
        once: bool,
        input: &[u8],
        timeout: Option<u32>,
    ) {
        let mut cmd = begin(&lease.to_string(), position, once, input);
        if let Command::BeginStep {
            timeout_seconds, ..
        } = &mut cmd
        {
            *timeout_seconds = timeout;
        }
        // A begin's deadline is its time plus the lower of its function's step timeout and its
        // own, 0 being none (T5, T9).
        let function = &self.run(lease.run).function;
        let default = self.functions[function].definition.step_timeout_seconds;
        let deadline = [default, timeout.filter(|&s| s != 0)]
            .into_iter()
            .flatten()
            .min()
            .map(|seconds| plus(self.now(), i64::from(seconds) * 1_000));
        let step = self
            .steps
            .entry((lease.run, position))
            .or_insert_with(|| Step {
                position,
                name: step_ref(position).name,
                once,
                input: Some(input.to_vec()),
                execution: lease.execution,
                failures: 0,
                output: None,
                error: None,
                sleep_until: None,
                deadline: None,
            });
        step.execution = lease.execution;
        step.deadline = deadline;
        let attempt = step.failures + 1;
        let name = step.name.clone();
        let begun = Begun::Run {
            attempt,
            timeout_at: deadline,
        };
        self.answered(who, cmd, Answer::StepBegun(begun)).await;
        let run = self.run_mut(lease.run);
        run.steps = position;
        run.step = Some(name);
        self.renew(lease);
        if deadline.is_some() {
            self.timed.insert(lease.run);
            let kinds = [Kind::StepBegan, Kind::StepDeadline, Kind::LeaseRenewed];
            self.committed(who, &kinds, vec![]);
        } else {
            self.committed(who, &[Kind::StepBegan, Kind::LeaseRenewed], vec![]);
        }
        self.check_run(lease.run).await;
    }

    /// Step `position` sleeps for `seconds`: the run is queued until then, with no lease, and the
    /// execution is over.
    async fn slept(&mut self, who: usize, lease: &Lease, position: u32, seconds: u32) {
        let due_at = plus(self.now(), i64::from(seconds) * 1_000);
        let cmd = sleep(&lease.to_string(), position, seconds);
        self.slept_by(who, lease, position, cmd, due_at).await;
    }

    /// Step `position` sleeps until `until`: ahead, as [`Self::slept`]; at the begin's time or
    /// before it, the step completes at once with null, and the execution goes on.
    async fn slept_until(&mut self, who: usize, lease: &Lease, position: u32, until: Timestamp) {
        let cmd = sleep_until(&lease.to_string(), position, until);
        if until > self.now() {
            return self.slept_by(who, lease, position, cmd, until).await;
        }
        let null = Answer::StepBegun(Begun::Completed {
            output: b"null".to_vec(),
        });
        self.answered(who, cmd, null).await;
        let name = step_ref(position).name;
        self.steps.insert(
            (lease.run, position),
            Step {
                position,
                name: name.clone(),
                once: false,
                input: None,
                execution: lease.execution,
                failures: 0,
                output: Some(b"null".to_vec()),
                error: None,
                sleep_until: None,
                deadline: None,
            },
        );
        self.passed.insert((lease.run, position));
        let run = self.run_mut(lease.run);
        run.steps = position;
        run.step = None;
        run.lost_leases = 0;
        self.renew(lease);
        let kinds = [Kind::StepBegan, Kind::StepCompleted, Kind::LeaseRenewed];
        self.committed(who, &kinds, vec![]);
        self.check_run(lease.run).await;
    }

    /// A sleep of step `position`, picked at random: for a number of seconds, until a time ahead,
    /// until a time that has passed, or refused for its range or its step fields.
    async fn sleep_any(&mut self, who: usize, lease: &Lease, position: u32, rng: &mut Seed) {
        let text = lease.to_string();
        let now = self.now().as_millis();
        match rng.pick(4) {
            0 => {
                let seconds = 1 + u32::try_from(rng.pick(30)).unwrap();
                self.slept(who, lease, position, seconds).await;
            }
            1 => {
                let until = time(now + 1 + i64::try_from(rng.pick(30_000)).unwrap());
                self.slept_until(who, lease, position, until).await;
            }
            2 => {
                let until = time(now - i64::try_from(rng.pick(60_001)).unwrap());
                self.slept_until(who, lease, position, until).await;
            }
            _ => {
                let (cmd, reason) = refused_sleep(&text, position, self.now(), rng);
                self.appends_nothing(who, cmd, Err(reason)).await;
            }
        }
    }

    /// `cmd` appends nothing, which is checked first, so a rule that takes what it must refuse
    /// fails here; then it answers `expected`, or is refused as invalid with that reason.
    async fn appends_nothing(&self, who: usize, cmd: Command, expected: Result<Answer, &str>) {
        let before = self.applied().await;
        let answer = self.send(who, cmd.clone()).await;
        assert_eq!(
            self.applied().await,
            before,
            "{cmd:?} appends nothing: {answer:?}"
        );
        match expected {
            Ok(expected) => assert_eq!(answer, Ok(expected), "{cmd:?}"),
            Err(reason) => {
                let observed = answer.as_ref().err().map(|r| (r.kind(), r.reason()));
                let expected = Some((ErrorKind::Invalid, Some(reason)));
                assert_eq!(observed, expected, "{cmd:?}: {answer:?}");
            }
        }
        self.settle().await;
    }

    /// TMR-3: a call of a timed-out execution answers `Conflict`, "this execution timed out",
    /// never a retry, a due time or an outcome, and appends nothing.
    async fn timed_out_refused(&self, who: usize, cmd: Command) {
        let before = self.applied().await;
        let result = self.send(who, cmd.clone()).await;
        assert_eq!(
            self.applied().await,
            before,
            "TMR-3 {cmd:?} appends nothing: {result:?}"
        );
        let observed = result.as_ref().err().map(|r| (r.kind(), r.hint()));
        assert_eq!(
            observed,
            Some((ErrorKind::Conflict, TIMED_OUT_HINT)),
            "TMR-3 {cmd:?}: {result:?}"
        );
        self.settle().await;
    }

    /// The store's applied records, once it has folded every acknowledged write.
    async fn applied(&self) -> u64 {
        if let Some(run) = self.runs.first() {
            self.ledger.get_run(&run.id.to_string()).await.unwrap();
        }
        crate::store::applied(&self.ledger.store.lock().unwrap()).unwrap()
    }

    /// Step `position` sleeps by `cmd`, until `due_at`: the run is queued until then, with no
    /// lease, and the execution is over.
    async fn slept_by(
        &mut self,
        who: usize,
        lease: &Lease,
        position: u32,
        cmd: Command,
        due_at: Timestamp,
    ) {
        self.answered(who, cmd, Answer::StepBegun(Begun::Sleeping { due_at }))
            .await;
        let name = step_ref(position).name;
        self.steps.insert(
            (lease.run, position),
            Step {
                position,
                name: name.clone(),
                once: false,
                input: None,
                execution: lease.execution,
                failures: 0,
                output: None,
                error: None,
                sleep_until: Some(due_at),
                deadline: None,
            },
        );
        let run = self.run_mut(lease.run);
        run.steps = position;
        run.step = Some(name);
        run.status = Status::Queued;
        run.due_at = Some(due_at);
        run.lease_until = None;
        self.committed(who, &[Kind::StepBegan, Kind::SleepScheduled], vec![]);
        self.check_run(lease.run).await;
    }

    /// The execution that claimed a sleeping run once due begins the sleep, with another duration,
    /// a `sleep_until` or no sleep field: it completes with output null, and the due time stays.
    /// A refused sleep before it appends nothing; begun again, it answers the same and appends
    /// nothing.
    async fn woke(&mut self, who: usize, lease: &Lease, position: u32, rng: &mut Seed) {
        let null = Answer::StepBegun(Begun::Completed {
            output: b"null".to_vec(),
        });
        let text = lease.to_string();
        if rng.pick(4) == 0 {
            let (cmd, reason) = refused_sleep(&text, position, self.now(), rng);
            self.appends_nothing(who, cmd, Err(reason)).await;
        }
        let first = rebegin(&text, position, self.now(), rng);
        self.answered(who, first, null.clone()).await;
        let step = self.steps.get_mut(&(lease.run, position)).unwrap();
        step.output = Some(b"null".to_vec());
        let run = self.run_mut(lease.run);
        run.step = None;
        run.lost_leases = 0;
        self.renew(lease);
        self.committed(who, &[Kind::StepCompleted, Kind::LeaseRenewed], vec![]);
        self.check_run(lease.run).await;
        let again = rebegin(&text, position, self.now(), rng);
        self.appends_nothing(who, again, Ok(null)).await;
        // Every begin's sleep fields are checked first: refused after the sleep completes too.
        if rng.pick(4) == 0 {
            let (cmd, reason) = refused_sleep(&text, position, self.now(), rng);
            self.appends_nothing(who, cmd, Err(reason)).await;
        }
    }

    /// Whether the step at `at` is a sleep: one that recorded a due time, woken or not, or one
    /// whose due time had passed as it began, which completed then.
    fn is_sleep(&self, at: (RunId, u32)) -> bool {
        self.steps.get(&at).is_some_and(|s| s.sleep_until.is_some()) || self.passed.contains(&at)
    }

    /// TMR-6 on `run` in the store: each of its sleeps keeps the due time its first begin set,
    /// through relabels, wakes, repeated begins and reopens, and a fork's copy keeps it too. Each
    /// pending sleep reads no output, and each completed one null, one that completed as it began
    /// too, in its run and in a fork that carries it (TMR-010). Checked before the journal's
    /// checks, which read the same step.
    fn sleeps_kept(&self, view: &ReadStore<'_>, run: &Run) {
        let sequence = run.sequence;
        for position in 1..=run.steps {
            let Some(model) = self
                .steps
                .get(&(run.id, position))
                .filter(|_| self.is_sleep((run.id, position)))
            else {
                continue;
            };
            let step = view.step(run.id, position).unwrap();
            assert_eq!(
                step.sleep_until, model.sleep_until,
                "TMR-6 the due time of step {position} of sequence {sequence} did not move",
            );
            // Pending, a sleep reads no output; completed, null, in its run and in a fork's copy.
            let carried = run.forked_from.as_ref().is_some_and(|f| position < f.step);
            assert_eq!(
                step.output, model.output,
                "TMR-010 step {position} of sequence {sequence}, a sleep (carried by a fork: \
                 {carried}), reads null once completed and nothing before",
            );
        }
    }

    /// TMR-5 on `id` in the store: no execution holds it while it sleeps, and each of its
    /// sleeps completes once. Its journal is read whole only when the model holds a sleep of it.
    fn sleeps_hold(&self, id: RunId) {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        let run = self.run(id);
        self.sleeps_kept(&view, run);
        holds_no_sleep(&view, run, run.sequence);
        if (1..=run.steps).any(|position| self.is_sleep((id, position))) {
            completes_once(&journal(&view, id), run.sequence, |at| {
                self.passed.contains(&(id, at))
            });
        }
    }

    /// TMR-6 on `id` in the store, from the store's reads alone, not the model's prediction: a
    /// deadline once read does not move, through puts, relabels, fires, forks of the run and
    /// reopens. A run read for the first time, just after the command that made it, has the
    /// deadline its creation set: its creation's time plus its function's run timeout as the store
    /// holds it then, or none. So a fork gets a fresh one from the function's current timeout,
    /// never its source's, and no other run gets one. Checked before the comparison with the
    /// model, so a broken rule fails it.
    fn deadline_kept(&self, view: &ReadStore<'_>, id: RunId, sequence: u64) {
        let found = view
            .run(id)
            .unwrap()
            .expect("a run the model holds is stored");
        let mut seen = self.deadlines.borrow_mut();
        if let Some(&kept) = seen.get(&id) {
            assert_eq!(
                found.deadline, kept,
                "TMR-6 the deadline of sequence {sequence} did not move"
            );
            return;
        }
        let timeout = view.function(&found.function).unwrap();
        let timeout = timeout.expect("a run's function is stored");
        let fresh = timeout
            .definition
            .run_timeout_seconds
            .map(|seconds| plus(found.created_at, i64::from(seconds) * 1_000));
        assert_eq!(
            found.deadline,
            fresh,
            "TMR-6 sequence {sequence} (a fork: {}) has the deadline its creation set, from its \
             function's run timeout then",
            found.forked_from.is_some(),
        );
        seen.insert(id, found.deadline);
    }

    /// TMR-6 on every run in the store.
    fn deadlines_hold(&self) {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        for run in &self.runs {
            self.deadline_kept(&view, run.id, run.sequence);
        }
    }

    /// TMR-1 and TMR-4 on every run in the store.
    fn timeouts_hold(&self) {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        for run in &self.runs {
            times_out_once(&conn, &view, run.id, run.sequence);
        }
        self.steps_time_out_in_time(&view);
    }

    /// TMR-1 and TMR-3 for step deadlines, in the store, on each run a begin gave one: a step's
    /// attempt timed out no earlier than its effective deadline, the later of its begin's deadline
    /// and the open before it plus the execution's lease length; and from then until the next
    /// claim, no call of the execution that held the run is in its journal.
    fn steps_time_out_in_time(&self, view: &ReadStore<'_>) {
        for &id in &self.timed {
            let sequence = self.run(id).sequence;
            let (mut lease_ms, mut claimant, mut timed_out) = (0, None, false);
            let mut began: HashMap<u32, Option<Timestamp>> = HashMap::new();
            for e in journal(view, id) {
                let call = match &e.kind {
                    JournalKind::Claimed { lease_until, .. } => {
                        lease_ms = lease_until.as_millis() - e.at.as_millis();
                        (claimant, timed_out) = (Some(e.by.clone()), false);
                        false
                    }
                    JournalKind::StepFailed {
                        position, error, ..
                    } if error.code.as_deref() == Some(STEP_TIMED_OUT) => {
                        let deadline = began.get(position).copied().flatten();
                        // The open in force: the last whose journal ends before this row.
                        let row: i64 = view
                            .0
                            .query_row(
                                "SELECT rowid FROM journal WHERE run_id = ?1 AND number = ?2",
                                rusqlite::params![id.to_string(), e.number],
                                |r| r.get(0),
                            )
                            .unwrap();
                        let open = self.opens.iter().rfind(|&&(_, last)| last < row).unwrap().0;
                        let effective = deadline.map(|d| d.max(plus(open, lease_ms)));
                        assert!(
                            effective.is_some_and(|effective| e.at >= effective),
                            "TMR-1 sequence {sequence}: step {position} timed out at {:?}, before \
                             its effective deadline {effective:?}",
                            e.at,
                        );
                        timed_out = true;
                        false
                    }
                    JournalKind::StepBegan {
                        position, deadline, ..
                    } => {
                        began.insert(*position, *deadline);
                        true
                    }
                    JournalKind::StepCompleted { .. }
                    | JournalKind::StepFailed { .. }
                    | JournalKind::BodyFailed { .. }
                    | JournalKind::Released { .. }
                    | JournalKind::Completed { .. }
                    | JournalKind::Failed { .. } => true,
                    _ => false,
                };
                assert!(
                    !(call && timed_out && claimant.as_ref() == Some(&e.by)),
                    "TMR-3 sequence {sequence}: the timed-out execution changed the run: {:?}",
                    e.kind,
                );
            }
        }
    }

    /// TMR-2 on a fire of `limit` at `now`, read from the store: `live` holds the runs the model
    /// had live with a deadline before the fire, by deadline, then ID as text, and `steps` the
    /// step timeouts the model has it take, which share the batch. The fire failed at most
    /// `limit` less those, wrote their failures and their end events earliest first, then by ID,
    /// and left none due that sorts before one it failed; after a batch that is not full, it left
    /// none due. And after the fire answered `fired` under its limit, by its own count, it left no
    /// timeout due, a step's included: an open step, begun with a deadline by the execution that
    /// holds a run whose deadline has not passed, past its effective deadline.
    fn batch_holds(
        &self,
        limit: FireLimit,
        now: Timestamp,
        live: &[(Timestamp, String)],
        (steps, fired): (usize, Option<u32>),
    ) {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        let mut batch = Vec::new();
        let mut left = Vec::new();
        let mut steps_left = Vec::new();
        for run in &self.runs {
            let found = ironflowx_execution::get_run(&view, &run.id.to_string()).unwrap();
            let lease = plus(self.opened, i64::from(found.lease_seconds) * 1_000);
            let effective = found.step_deadline.map(|deadline| deadline.max(lease));
            let passed = found.deadline.is_some_and(|deadline| deadline <= now);
            if found.status == Status::Running && !passed && effective.is_some_and(|e| e <= now) {
                steps_left.push((effective, found.steps, found.sequence));
            }
        }
        for (deadline, text) in live {
            let key = (*deadline, text.clone());
            if ironflowx_execution::get_run(&view, text)
                .unwrap()
                .ended_at
                .is_none()
            {
                if *deadline <= now {
                    left.push(key);
                }
                continue;
            }
            let sequence: u64 = conn
                .query_row(
                    "SELECT sequence FROM events WHERE name = 'ironflowx.run.failed' \
                     AND json_extract(CAST(data AS TEXT), '$.run_id') = ?1",
                    [text],
                    |row| row.get(0),
                )
                .unwrap();
            // The fold adds a journal row for each entry in the record's order, and the journal
            // deletes none, so its rowid is the order of the fire's entries.
            let entry: i64 = conn
                .query_row(
                    "SELECT rowid FROM journal WHERE run_id = ?1 AND kind = 'failed'",
                    [text],
                    |row| row.get(0),
                )
                .unwrap();
            batch.push((sequence, entry, key));
        }
        batch.sort_unstable_by_key(|&(_, entry, _)| entry);
        let entries: Vec<_> = batch.iter().map(|(_, _, key)| key.clone()).collect();
        batch.sort_unstable_by_key(|&(sequence, ..)| sequence);
        let written: Vec<_> = batch.into_iter().map(|(_, _, key)| key).collect();
        assert_eq!(
            entries, written,
            "TMR-2 a fire's failures and end events are in one order"
        );
        let full_limit = limit.get();
        let limit = usize::from(full_limit) - steps;
        assert!(
            written.len() <= limit,
            "TMR-2 a fire of limit {limit} failed {} runs",
            written.len()
        );
        assert!(
            written.is_sorted()
                && written
                    .last()
                    .is_none_or(|last| left.first().is_none_or(|first| last < first)),
            "TMR-2 a fire wrote {written:?}, not the earliest first, then by ID, before {left:?}"
        );
        assert!(
            written.len() == limit || left.is_empty(),
            "TMR-2 a batch of {} under its limit {limit} left {left:?} due",
            written.len()
        );
        let full = fired.is_none_or(|fired| fired == u32::from(full_limit));
        assert!(
            full || (left.is_empty() && steps_left.is_empty()),
            "TMR-2 a fire that answered {fired:?} of its limit {full_limit} left the runs {left:?} \
             and the steps (effective deadline, step, sequence) {steps_left:?} due",
        );
    }

    /// `Fire` by `who`, an embedder here: the engine's own attribution is the engine's tests'.
    /// Each queued or running run due at its deadline, and each open step due at its effective
    /// deadline (`step_due`), earliest first then by run ID as text, up to `limit`, in one record:
    /// a run fails with `ironflowx.run_timed_out`, with an end event; a step's attempt fails with
    /// `ironflowx.step_timed_out`, retried, and its execution is over, timed out. The answer names
    /// the first deadline left. Nothing due commits nothing.
    async fn fire(&mut self, who: usize, limit: FireLimit) {
        let now = self.now();
        let mut live: Vec<_> = self
            .runs
            .iter()
            .filter(|run| run.ended_at.is_none())
            .filter_map(|run| Some((run.deadline?, run.id.to_string(), run.id, None)))
            .collect();
        for run in &self.runs {
            if let Some((position, effective)) = self.step_due(run, now) {
                live.push((effective, run.id.to_string(), run.id, Some(position)));
            }
        }
        live.sort_unstable_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let fired: Vec<_> = live
            .iter()
            .take_while(|&&(deadline, ..)| deadline <= now)
            .take(usize::from(limit.get()))
            .map(|&(deadline, _, id, step)| (deadline, id, step))
            .collect();
        let next_due = live.get(fired.len()).map(|&(deadline, ..)| deadline);
        let result = self.send(who, Command::Fire { limit }).await;
        // A read waits for the fold; TMR-1 and TMR-4 are checked first, so a broken rule fails
        // them, not the comparison with the model.
        if let Some(run) = self.runs.first() {
            self.ledger.get_run(&run.id.to_string()).await.unwrap();
        }
        self.timeouts_hold();
        let runs: Vec<_> = live
            .iter()
            .filter(|(.., step)| step.is_none())
            .map(|(deadline, text, ..)| (*deadline, text.clone()))
            .collect();
        let steps = fired.iter().filter(|(.., step)| step.is_some()).count();
        let answered = match &result {
            Ok(Answer::Fired { fired, .. }) => Some(*fired),
            _ => None,
        };
        self.batch_holds(limit, now, &runs, (steps, answered));
        let count = u32::try_from(fired.len()).unwrap();
        assert_eq!(
            result,
            Ok(Answer::Fired {
                fired: count,
                next_due
            }),
            "Fire at {now:?}"
        );
        if fired.is_empty() {
            self.settle().await;
            return;
        }
        let (mut kinds, mut ends) = (Vec::new(), Vec::new());
        for &(deadline, id, step) in &fired {
            if let Some(position) = step {
                kinds.extend(self.step_timed_out(id, position).await);
                continue;
            }
            let message = format!(
                "the run passed its deadline, {} ms after the epoch",
                deadline.as_millis()
            );
            let run = self.run_mut(id);
            (run.due_at, run.retry) = (None, None);
            self.end(
                id,
                Status::Failed,
                Some(run_error(Some(TIMED_OUT), &message, None)),
            );
            kinds.push(Kind::RunFailed);
            ends.push(id);
        }
        self.commit_ends(who, &kinds, &ends).await;
        for &(_, id, _) in &fired {
            self.check_run(id).await;
        }
    }

    /// A fire timed out step `position` of `id`: the attempt fails, retried after the policy's
    /// delay, whose jitter the ledger draws, so its due time is read and checked against its
    /// bounds; or, on the last attempt or for a once step, recorded as the step's outcome, the run
    /// queued due now. Either way the execution is over, timed out. Answers the entries' kinds.
    async fn step_timed_out(&mut self, id: RunId, position: u32) -> Vec<Kind> {
        let now = self.now();
        let step = &self.steps[&(id, position)];
        let message = format!(
            "step {position} {:?} passed its deadline, {} ms after the epoch",
            step.name,
            step.deadline.unwrap().as_millis()
        );
        let failures = step.failures + 1;
        let policy = &self.functions[&self.run(id).function].definition;
        let error = run_error(Some(STEP_TIMED_OUT), &message, Some(step_ref(position)));
        if step.once || failures >= policy.max_attempts.unwrap_or(10) {
            let step = self.steps.get_mut(&(id, position)).unwrap();
            (step.error, step.failures) = (Some(error.clone()), failures);
            let run = self.run_mut(id);
            run.status = Status::Queued;
            run.due_at = Some(now);
            run.lease_until = None;
            run.lost_leases = 0;
            run.step = None;
            run.error = Some(error);
            run.timed_out = true;
            return vec![Kind::StepFailed, Kind::Released];
        }
        let first = policy.first_delay_seconds.unwrap_or(1);
        let longest = policy.max_delay_seconds.unwrap_or(300_u32.max(first));
        let base = i64::from(first.saturating_mul(2_u32.pow(failures - 1)).min(longest)) * 1_000;
        let due_at = self.ledger.get_run(&id.to_string()).await.unwrap().due_at;
        let due_at = due_at.expect("a retried run is due");
        let delay = due_at.as_millis() - now.as_millis();
        assert!(
            (base - base / 10..=base + base / 10).contains(&delay),
            "a step timeout's retry is due {delay} ms on, of {base}"
        );
        self.steps.get_mut(&(id, position)).unwrap().failures = failures;
        self.end_execution(id);
        let run = self.run_mut(id);
        run.status = Status::Queued;
        run.due_at = Some(due_at);
        run.lease_until = None;
        run.lost_leases = 0;
        run.retry = Some(RetryTarget::Step(position));
        run.error = Some(error);
        run.timed_out = true;
        vec![Kind::RetryScheduled]
    }

    async fn record_output(&mut self, who: usize, lease: &Lease, position: u32, output: &[u8]) {
        self.answered(
            who,
            complete_step(&lease.to_string(), position, output),
            Answer::StepCompleted {
                output: output.to_vec(),
            },
        )
        .await;
        self.steps.get_mut(&(lease.run, position)).unwrap().output = Some(output.to_vec());
        let run = self.run_mut(lease.run);
        run.step = None;
        run.lost_leases = 0;
        self.renew(lease);
        self.committed(who, &[Kind::StepCompleted, Kind::LeaseRenewed], vec![]);
        self.check_run(lease.run).await;
    }

    async fn record_step_error(
        &mut self,
        who: usize,
        lease: &Lease,
        position: u32,
        cmd: Command,
        error: RunError,
    ) {
        let (answer, reported) = if matches!(cmd, Command::BeginStep { .. }) {
            (
                Answer::StepBegun(Begun::Failed {
                    error: error.clone(),
                }),
                false,
            )
        } else {
            (
                Answer::StepFailed {
                    error: error.clone(),
                },
                true,
            )
        };
        self.answered(who, cmd, answer).await;
        let step = self.steps.get_mut(&(lease.run, position)).unwrap();
        step.error = Some(error.clone());
        step.failures += u32::from(reported);
        let run = self.run_mut(lease.run);
        run.step = None;
        run.lost_leases = 0;
        let kind = if error.code.is_some() {
            Kind::StepFailed
        } else {
            Kind::StepFailedWithoutCode
        };
        run.error = Some(error);
        self.renew(lease);
        self.committed(who, &[kind, Kind::LeaseRenewed], vec![]);
        self.check_run(lease.run).await;
    }

    async fn released(&mut self, who: usize, lease: &Lease) {
        let due_at = self.now();
        self.answered(
            who,
            release(&lease.to_string()),
            Answer::Released { due_at },
        )
        .await;
        self.end_execution(lease.run);
        let run = self.run_mut(lease.run);
        run.status = Status::Queued;
        run.due_at = Some(due_at);
        run.lease_until = None;
        self.committed(who, &[Kind::Released], vec![]);
        self.check_run(lease.run).await;
    }

    async fn retried(
        &mut self,
        who: usize,
        lease: &Lease,
        target: RetryTarget,
        cmd: Command,
        error: RunError,
    ) -> Timestamp {
        // The report's lower bound, 3 s, dominates even the maximum jitter on the 1 s policy.
        let due_at = plus(self.now(), 3_000);
        self.answered(who, cmd, Answer::Retried { due_at }).await;
        if let RetryTarget::Step(position) = target {
            self.steps.get_mut(&(lease.run, position)).unwrap().failures += 1;
        }
        self.end_execution(lease.run);
        let run = self.run_mut(lease.run);
        run.status = Status::Queued;
        run.due_at = Some(due_at);
        run.lease_until = None;
        run.lost_leases = 0;
        run.body_failures += u32::from(target == RetryTarget::Body);
        run.retry = Some(target);
        run.error = Some(error);
        self.committed(who, &[Kind::RetryScheduled], vec![]);
        self.check_run(lease.run).await;
        due_at
    }

    async fn commit_ends(&mut self, who: usize, kinds: &[Kind], ids: &[RunId]) {
        let mut events = Vec::new();
        if !ids.is_empty() {
            let page = self
                .ledger
                .list_events(200.try_into().ok(), None, None)
                .await
                .unwrap();
            assert_eq!(page.next, None, "end events fit one page");
            for (index, (id, observed)) in ids
                .iter()
                .zip(page.events.iter().rev().skip(self.events.len()))
                .enumerate()
            {
                let run = self.run(*id);
                let mut data = format!(
                    r#"{{"run_id":"{}","function":"{}","code":"{}""#,
                    id, run.function, run.code,
                );
                let name = match run.status {
                    Status::Completed => "ironflowx.run.completed",
                    Status::Failed => {
                        let error = run.error.as_ref().unwrap();
                        data.push_str(r#","error":{"#);
                        if let Some(code) = &error.code {
                            data.push_str(&format!(r#""code":"{code}","#));
                        }
                        // The scenarios' messages use only ASCII and need at most quote escaping.
                        data.push_str(&format!(r#""message":{:?}}}"#, error.message));
                        "ironflowx.run.failed"
                    }
                    other => panic!("an end event for {other:?}"),
                };
                data.push('}');
                events.push(Event {
                    content_type: None,
                    sequence: u64::try_from(self.events.len() + index).unwrap() + 1,
                    id: observed.id,
                    name: name.into(),
                    data: data.into_bytes(),
                    metadata: None,
                    version: 1,
                    idempotency_key: None,
                    time: self.now(),
                    emitted_by: attributed(who),
                });
            }
            assert_eq!(events.len(), ids.len(), "RUN-2 missing end event");
            assert_eq!(
                page.events.len(),
                self.events.len() + ids.len(),
                "RUN-2 extra end event"
            );
            assert_eq!(
                page.events
                    .iter()
                    .take(events.len())
                    .rev()
                    .collect::<Vec<_>>(),
                events.iter().collect::<Vec<_>>(),
                "RUN-2 end event",
            );
        }
        self.committed(who, kinds, events);
    }

    async fn finished(&mut self, who: usize, lease: &Lease, output: &[u8]) -> RunEnd {
        let run = self.run(lease.run);
        let cmd = complete(&lease.to_string(), run.steps, output);
        let end = self.end(lease.run, Status::Completed, run.error.clone());
        self.answered(who, cmd, Answer::RunEnded(end.clone())).await;
        self.run_mut(lease.run).output = Some(output.to_vec());
        self.commit_ends(who, &[Kind::RunCompleted], &[lease.run])
            .await;
        self.check_run(lease.run).await;
        end
    }

    async fn failed(&mut self, who: usize, lease: &Lease, cmd: Command, error: RunError) -> RunEnd {
        let mut kinds = Vec::new();
        if let Command::FailRun { failed_step, .. } = &cmd {
            let run = self.run_mut(lease.run);
            run.lost_leases = 0;
            if failed_step.is_some() {
                kinds.push(Kind::StepFailureReported);
            } else {
                kinds.push(Kind::BodyFailureReported);
                run.body_failures += 1;
            }
        }
        kinds.push(match (&error.code, &error.step) {
            (None, _) => Kind::RunFailedWithoutCode,
            (Some(_), Some(_)) => Kind::RunFailedAtStep,
            (Some(_), None) => Kind::RunFailed,
        });
        let end = self.end(lease.run, Status::Failed, Some(error));
        let answer = if matches!(cmd, Command::BeginStep { .. }) {
            Answer::StepBegun(Begun::Ended(end.clone()))
        } else {
            Answer::RunEnded(end.clone())
        };
        self.answered(who, cmd, answer).await;
        self.commit_ends(who, &kinds, &[lease.run]).await;
        self.check_run(lease.run).await;
        end
    }

    async fn emit(&mut self, emit: Emit) {
        self.emit_submission(Events::Emit(emit.clone()), &[emit])
            .await;
    }

    async fn batch(&mut self, emits: Vec<Emit>) {
        self.emit_submission(Events::Batch(emits.clone()), &emits)
            .await;
    }

    async fn emit_submission(&mut self, submission: Events, sent: &[Emit]) {
        let submitted = self
            .ledger
            .submit(Submission::Events(submission), actor(1))
            .await
            .unwrap();
        let answers = items(submitted.outcome);
        assert_eq!(answers.len(), sent.len(), "RUN-6 batch outcomes");
        let mut new_events = Vec::<Event>::new();
        let mut kinds = Vec::new();
        let mut made = Vec::new();
        for (emit, answer) in sent.iter().zip(answers) {
            if emit.name.is_empty() {
                assert!(
                    matches!(answer, ItemOutcome::Refused(refusal)
                    if refusal.kind() == ErrorKind::Invalid),
                    "RUN-6 invalid batch item"
                );
                continue;
            }
            let previous = emit.idempotency_key.as_ref().and_then(|key| {
                self.events
                    .iter()
                    .chain(&new_events)
                    .find(|event| event.idempotency_key.as_ref() == Some(key))
            });
            if let Some(previous) = previous {
                assert_eq!(answer, ItemOutcome::Duplicate(previous.id), "RUN-6");
                continue;
            }
            let ItemOutcome::New(id) = answer else {
                panic!("RUN-6 emit answered {answer:?}");
            };
            assert!(
                self.events
                    .iter()
                    .chain(&new_events)
                    .all(|event| event.id != id),
                "RUN-6 a new event has a fresh ID",
            );
            new_events.push(Event {
                content_type: None,
                sequence: u64::try_from(self.events.len() + new_events.len()).unwrap() + 1,
                id,
                name: emit.name.clone(),
                data: emit.data.clone().unwrap(),
                metadata: emit.metadata.clone(),
                version: emit.version.unwrap(),
                idempotency_key: emit.idempotency_key.clone(),
                time: self.now(),
                emitted_by: attributed(1),
            });
            let triggered: Vec<_> = self
                .functions
                .values()
                .filter(|f| f.definition.triggers.contains(&emit.name))
                .map(|f| f.definition.name.clone())
                .collect();
            let filter = crate::RunFilter {
                event_id: Some(id.to_string()),
                ..Default::default()
            };
            let page = self
                .ledger
                .list_runs(filter, 200.try_into().ok(), None)
                .await
                .unwrap();
            assert_eq!(
                page.runs.len(),
                triggered.len(),
                "RUN-6 one run per trigger"
            );
            assert_eq!(page.next, None, "RUN-6 all triggered runs");
            for (function, observed) in triggered.iter().zip(page.runs.iter().rev()) {
                kinds.extend(self.created(
                    observed.id,
                    function,
                    Origin::Event(id),
                    1,
                    Kind::RunTriggered,
                ));
                made.push(observed.id);
            }
        }
        if !new_events.is_empty() {
            self.committed(1, &kinds, new_events);
        }
        // Checked once the model holds the whole submission, its record counted.
        for id in &made {
            self.check_run(*id).await;
        }
        if made.is_empty() {
            self.settle().await;
        }
    }
}
