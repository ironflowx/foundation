use std::cell::Cell;
use std::collections::BTreeMap;

use ironflowx_core::{Emitter, EventId, RunId, Timestamp};

use crate::{
    Event, ExecutionTables, ExecutionView, Function, JournalBefore, JournalRow, ListedError,
    Origin, PageBudget, QueuedBecause, Recorded, RetryTarget, Run, RunError, RunSummary, Status,
    Step,
};

/// In-memory execution tables for this repository's tests.
#[derive(Default)]
pub struct MemoryTables {
    pub events: BTreeMap<String, Event>,
    pub functions: BTreeMap<String, Function>,
    pub runs: BTreeMap<String, Run>,
    pub carried: BTreeMap<(String, u32), RunId>,
    pub steps: BTreeMap<(String, u32), Step>,
    pub start_keys: BTreeMap<String, RunId>,
    /// Each run's journal, in number order.
    pub journals: BTreeMap<String, Vec<JournalRow>>,
    pub run_reads: Cell<usize>,
    pub step_reads: Cell<usize>,
}

/// A run as a list shows it.
pub fn summary(r: &Run) -> RunSummary {
    RunSummary {
        id: r.id,
        sequence: r.sequence,
        function: r.function.clone(),
        code: r.code.clone(),
        status: r.status,
        event: match r.origin {
            Origin::Event(id) => Some(id),
            Origin::Input(_) => None,
        },
        created_at: r.created_at,
        created_by: r.created_by.clone(),
        due_at: r.due_at,
        execution: r.execution,
        lease_until: r.lease_until,
        lost_leases: r.lost_leases,
        steps: r.steps,
        step: r.step.clone(),
        error: r.error.as_ref().map(|e| ListedError {
            code: e.code.clone(),
            step: e.step.clone(),
        }),
        ended_at: r.ended_at,
        body_failures: r.body_failures,
    }
}

impl ExecutionView for MemoryTables {
    type Error = String;

    fn function(&self, name: &str) -> Result<Option<Function>, String> {
        Ok(self.functions.get(name).cloned())
    }

    fn triggered_by(&self, event: &str, other_than: &str) -> Result<u64, String> {
        let triggered = self.functions.values().filter(|f| {
            f.definition.name != other_than && f.definition.triggers.iter().any(|t| t == event)
        });
        Ok(triggered.count() as u64)
    }

    fn function_count(&self) -> Result<u64, String> {
        Ok(self.functions.len() as u64)
    }

    fn functions_after(&self, after: Option<&str>, limit: u32) -> Result<Vec<Function>, String> {
        let after = after.map_or(std::ops::Bound::Unbounded, |a| {
            std::ops::Bound::Excluded(a.to_owned())
        });
        let page = self.functions.range((after, std::ops::Bound::Unbounded));
        Ok(page.take(limit as usize).map(|(_, f)| f.clone()).collect())
    }

    fn run(&self, id: RunId) -> Result<Option<Run>, String> {
        self.run_reads.set(self.run_reads.get() + 1);
        Ok(self.runs.get(&id.to_string()).cloned())
    }

    fn started(&self, key: &str) -> Result<Option<(RunId, String)>, String> {
        let Some(run) = self.start_keys.get(key) else {
            return Ok(None);
        };
        let run = self.runs.get(&run.to_string());
        let run = run.ok_or_else(|| format!("the run of start key {key:?} is lost"))?;
        Ok(Some((run.id, run.function.clone())))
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
        let mut runs: Vec<_> = self
            .runs
            .values()
            .filter(|r| before.is_none_or(|b| r.sequence < b))
            .filter(|r| function.is_none_or(|f| r.function == f))
            .filter(|r| code.is_none_or(|c| r.code == c))
            .filter(|r| status.is_none_or(|s| r.status == s))
            .filter(|r| event.is_none_or(|e| r.origin == Origin::Event(e)))
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r.sequence));
        Ok(runs.into_iter().take(limit as usize).map(summary).collect())
    }

    fn recorded_origin(&self, run: RunId, position: u32) -> Result<Option<RunId>, String> {
        let key = (run.to_string(), position);
        if let Some(origin) = self.carried.get(&key) {
            return Ok(Some(*origin));
        }
        let step = self
            .steps
            .get(&key)
            .ok_or_else(|| format!("step {position} of {run} is lost"))?;
        Ok(step.resolved().then_some(run))
    }

    fn step(&self, run: RunId, position: u32) -> Result<Step, String> {
        self.step_reads.set(self.step_reads.get() + 1);
        let origin = self
            .carried
            .get(&(run.to_string(), position))
            .copied()
            .unwrap_or(run);
        let step = self.steps.get(&(origin.to_string(), position)).cloned();
        step.ok_or_else(|| format!("step {position} of {run} is lost"))
    }

    fn triggered(&self, event: &str) -> Result<Vec<crate::Triggered>, String> {
        let triggered = self
            .functions
            .values()
            .filter(|f| f.definition.triggers.iter().any(|t| t == event));
        let row = |f: &Function| {
            let d = &f.definition;
            (d.name.clone(), d.code.clone(), d.run_timeout_seconds)
        };
        Ok(triggered.map(row).collect())
    }

    fn run_event(&self, id: EventId) -> Result<Event, String> {
        let event = self.events.get(&id.to_string()).cloned();
        event.ok_or_else(|| format!("event {id} is lost"))
    }

    fn last_run_sequence(&self) -> Result<u64, String> {
        Ok(self.runs.values().map(|r| r.sequence).max().unwrap_or(0))
    }

    fn claimable(
        &self,
        pairs: &[(String, String)],
        now: Timestamp,
        opened: Timestamp,
        skip: u32,
    ) -> Result<Option<Run>, String> {
        let due_at = |r: &Run| match r.status {
            Status::Queued => r.due_at,
            Status::Running => crate::lapses_at(r, opened),
            Status::Completed | Status::Failed => None,
        };
        let mut due: Vec<_> = pairs
            .iter()
            .flat_map(|(name, code)| {
                self.runs
                    .values()
                    .filter(move |r| &r.function == name && &r.code == code)
            })
            .filter(|r| due_at(r).is_some_and(|d| d <= now))
            .collect();
        due.sort_by_key(|r| (due_at(r), r.sequence));
        Ok(due.into_iter().nth(skip as usize).cloned())
    }

    fn journal_rows(
        &self,
        run: RunId,
        position: Option<u32>,
        after: u32,
        budget: &mut PageBudget,
    ) -> Result<Vec<JournalRow>, String> {
        let id = run.to_string();
        let error = |e: &RunError| e.code.as_ref().map_or(0, String::len) + e.message.len();
        let step = |position| self.steps.get(&(id.clone(), position));
        let carried = |origin: &RunId, position| self.steps.get(&(origin.to_string(), position));
        let run = self.runs.get(&id);
        // As `JournalEntry::payload_bytes` counts it, of the rows it would read.
        let bytes = |recorded: &Recorded| match recorded {
            Recorded::Carried { position, origin } => carried(origin, *position).map_or(0, |s| {
                s.input.as_ref().map_or(0, Vec::len)
                    + s.output.as_ref().map_or(0, Vec::len)
                    + s.error.as_ref().map_or(0, error)
            }),
            Recorded::Created { .. } | Recorded::ForkFrom { .. } => match run.map(|r| &r.origin) {
                Some(Origin::Input(input)) => input.len(),
                Some(Origin::Event(_)) | None => 0,
            },
            Recorded::StepBegan { position, .. } => step(*position)
                .and_then(|s| s.input.as_ref())
                .map_or(0, Vec::len),
            Recorded::StepCompleted { position } => step(*position)
                .and_then(|s| s.output.as_ref())
                .map_or(0, Vec::len),
            Recorded::Completed => run.and_then(|r| r.output.as_ref()).map_or(0, Vec::len),
            Recorded::StepFailed { error: e, .. }
            | Recorded::BodyFailed { error: e, .. }
            | Recorded::Failed { error: e, .. } => error(e),
            Recorded::ForkTo { .. }
            | Recorded::Relabelled { .. }
            | Recorded::Claimed { .. }
            | Recorded::Released
            | Recorded::Slept { .. } => 0,
        };
        let mut rows = Vec::new();
        // By position, the latest claim not yet read, as the SQL read keeps it.
        let mut claim = None;
        for row in self.journals.get(&id).into_iter().flatten() {
            if row.number <= after {
                continue;
            }
            match position {
                Some(_) if matches!(row.recorded, Recorded::Claimed { .. }) => {
                    claim = Some(row);
                    continue;
                }
                Some(p) if row.recorded.position() != Some(p) => continue,
                _ if !budget.take(bytes(&row.recorded)) => break,
                _ => {}
            }
            rows.extend(claim.take().cloned());
            rows.push(row.clone());
        }
        // As the SQL read: entries it would read without their run are a lost row.
        if !rows.is_empty() && run.is_none() {
            return Err(format!("run {id} is lost"));
        }
        Ok(rows)
    }

    fn held(
        &self,
        function: &str,
        code: &str,
        now: Timestamp,
        opened: Timestamp,
    ) -> Result<u64, String> {
        let held = self.runs.values().filter(|r| {
            r.function == function
                && r.code == code
                && r.status == Status::Running
                && crate::lapses_at(r, opened).is_some_and(|at| at > now)
        });
        Ok(held.count() as u64)
    }

    fn queued_because(&self, run: RunId) -> Result<QueuedBecause, String> {
        let id = run.to_string();
        let rows = self.journals.get(&id).into_iter().flatten();
        rows.rev()
            .find_map(|row| match row.recorded {
                Recorded::Created { .. } => Some(QueuedBecause::Created),
                Recorded::Released => Some(QueuedBecause::Released),
                Recorded::Slept { .. } => Some(QueuedBecause::Slept),
                Recorded::Relabelled { .. } => Some(QueuedBecause::Relabelled),
                Recorded::ForkFrom { .. } => Some(QueuedBecause::Forked),
                Recorded::BodyFailed { .. }
                | Recorded::StepFailed {
                    due_at: Some(_), ..
                } => Some(QueuedBecause::Retried),
                Recorded::ForkTo { .. }
                | Recorded::Carried { .. }
                | Recorded::Claimed { .. }
                | Recorded::StepBegan { .. }
                | Recorded::StepCompleted { .. }
                | Recorded::StepFailed { due_at: None, .. }
                | Recorded::Completed
                | Recorded::Failed { .. } => None,
            })
            .ok_or_else(|| format!("the journal of {id} is lost"))
    }

    fn journal_length(&self, run: RunId) -> Result<u32, String> {
        let id = run.to_string();
        let rows = self.journals.get(&id);
        let last = rows.and_then(|r| r.last()).map(|row| row.number);
        last.ok_or_else(|| format!("the journal of {id} is lost"))
    }

    fn deadlines(&self, limit: u32) -> Result<Vec<(RunId, Timestamp)>, String> {
        let mut live: Vec<_> = self
            .runs
            .iter()
            .filter(|(_, r)| matches!(r.status, Status::Queued | Status::Running))
            .filter_map(|(id, r)| Some((r.deadline?, id, r.id)))
            .collect();
        live.sort_unstable_by_key(|&(deadline, id, _)| (deadline, id));
        let live = live.into_iter().take(limit as usize);
        Ok(live.map(|(deadline, _, id)| (id, deadline)).collect())
    }

    fn step_deadlines(
        &self,
        now: Timestamp,
        opened: Timestamp,
        limit: u32,
    ) -> Result<Vec<(RunId, u32, Timestamp)>, String> {
        let mut counting = Vec::new();
        for (id, r) in &self.runs {
            if r.status != Status::Running || r.deadline.is_some_and(|d| d <= now) {
                continue;
            }
            let Some(step) = self.steps.get(&(id.clone(), r.steps)) else {
                continue;
            };
            let Some(deadline) = step.deadline else {
                continue;
            };
            if step.resolved() || step.execution != r.execution {
                continue;
            }
            let effective = crate::step_due_at(deadline, r.lease_seconds, opened);
            counting.push((effective, id, r.id, step.position));
        }
        counting.sort_unstable_by_key(|&(effective, id, ..)| (effective, id));
        let counting = counting.into_iter().take(limit as usize);
        Ok(counting
            .map(|(effective, _, id, position)| (id, position, effective))
            .collect())
    }

    fn journal_before(
        &self,
        run: RunId,
        through: u32,
        positions: &[u32],
    ) -> Result<JournalBefore, String> {
        let mut before = JournalBefore::default();
        let mut failures = BTreeMap::<(u32, Option<String>), u32>::new();
        let rows = self.journals.get(&run.to_string()).into_iter().flatten();
        for row in rows.take_while(|row| row.number <= through) {
            match &row.recorded {
                Recorded::Claimed { execution, .. } => before.execution = *execution,
                Recorded::BodyFailed { .. } => before.body_failures += 1,
                Recorded::StepFailed {
                    position, error, ..
                } if positions.contains(position) => {
                    *failures.entry((*position, error.code.clone())).or_default() += 1;
                }
                _ => {}
            }
        }
        before.step_failures = failures
            .into_iter()
            .map(|((position, code), count)| (position, code, count))
            .collect();
        Ok(before)
    }
}

fn stored_run(runs: &mut BTreeMap<String, Run>, id: RunId) -> Result<&mut Run, String> {
    runs.get_mut(&id.to_string())
        .ok_or_else(|| format!("run {id} is lost"))
}

fn running_run(runs: &mut BTreeMap<String, Run>, id: RunId) -> Result<&mut Run, String> {
    let run = stored_run(runs, id)?;
    if run.status != Status::Running {
        return Err(format!("run {id} is not running"));
    }
    Ok(run)
}

fn open_step(
    steps: &mut BTreeMap<(String, u32), Step>,
    run: RunId,
    position: u32,
) -> Result<&mut Step, String> {
    let step = steps
        .get_mut(&(run.to_string(), position))
        .ok_or_else(|| format!("step {position} of {run} is lost"))?;
    if step.resolved() {
        return Err(format!("step {position} has an outcome"));
    }
    Ok(step)
}

impl ExecutionTables for MemoryTables {
    type Error = String;

    fn put_function(&mut self, f: &Function) -> Result<(), String> {
        let mut function = f.clone();
        let triggers = &mut function.definition.triggers;
        triggers.sort_unstable();
        if triggers.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(format!(
                "function {:?} repeats a trigger",
                f.definition.name
            ));
        }
        self.functions.insert(f.definition.name.clone(), function);
        Ok(())
    }

    fn carry_step(&mut self, run: RunId, position: u32, origin: RunId) -> Result<(), String> {
        let key = (run.to_string(), position);
        if self.carried.contains_key(&key) {
            return Err("carried step already exists".into());
        }
        self.carried.insert(key, origin);
        Ok(())
    }

    fn create_fork(
        &mut self,
        fork: &crate::RunForked,
        time: Timestamp,
        by: &Emitter,
    ) -> Result<(), String> {
        let crate::RunForked {
            run,
            sequence,
            function,
            code,
            source,
            ..
        } = fork;

        let origin = self
            .runs
            .get(&source.run_id.to_string())
            .ok_or("fork source lost")?
            .origin
            .clone();
        self.create_run(&Run {
            id: *run,
            sequence: *sequence,
            function: function.to_owned(),
            code: code.to_owned(),
            forked_from: Some(*source),
            origin,
            status: Status::Queued,
            created_by: by.clone(),
            created_at: time,
            due_at: Some(time),
            execution: 0,
            lease_until: None,
            lease_seconds: 0,
            claimed_by: None,
            lost_leases: 0,
            body_failures: 0,
            retry: None,
            steps: source.step - 1,
            step: None,
            output: None,
            error: None,
            ended_at: None,
            relabelled: false,
            deadline: None,
            timed_out: false,
            step_deadline: None,
            journal_length: 0,
        })
    }

    fn create_run(&mut self, run: &Run) -> Result<(), String> {
        let id = run.id.to_string();
        if self.runs.contains_key(&id) || self.runs.values().any(|r| r.sequence == run.sequence) {
            return Err(format!(
                "run {id} or sequence {} is already stored",
                run.sequence
            ));
        }
        self.runs.insert(id, run.clone());
        Ok(())
    }

    fn claim(
        &mut self,
        run: RunId,
        execution: u32,
        lease_until: Timestamp,
        lease_seconds: u32,
        by: &Emitter,
    ) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        r.status = Status::Running;
        r.execution = execution;
        r.lease_until = Some(lease_until);
        r.lease_seconds = lease_seconds;
        r.claimed_by = Some(by.clone());
        r.due_at = None;
        r.retry = None;
        r.relabelled = false;
        r.timed_out = false;
        let last = r.steps;
        end_execution(&mut self.steps, run, last);
        Ok(())
    }

    fn renew(&mut self, run: RunId, lease_until: Timestamp) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        r.lease_until = Some(lease_until);
        Ok(())
    }

    fn lose_lease(&mut self, run: RunId, lost_leases: u32) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        r.lost_leases = lost_leases;
        Ok(())
    }

    fn release(&mut self, run: RunId, at: Timestamp) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        r.status = Status::Queued;
        r.due_at = Some(at);
        r.lease_until = None;
        let last = r.steps;
        end_execution(&mut self.steps, run, last);
        Ok(())
    }

    fn sleep(&mut self, run: RunId, position: u32, due_at: Timestamp) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        let step = open_step(&mut self.steps, run, position)?;
        if step.sleep_until.is_some() {
            return Err(format!("step {position} of {run} already sleeps"));
        }
        step.sleep_until = Some(due_at);
        r.status = Status::Queued;
        r.due_at = Some(due_at);
        r.lease_until = None;
        Ok(())
    }

    fn fail_run(&mut self, run: RunId, error: &RunError, at: Timestamp) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        if !matches!(r.status, Status::Queued | Status::Running) {
            return Err(format!("run {run} has ended"));
        }
        r.status = Status::Failed;
        r.error = Some(error.clone());
        r.ended_at = Some(at);
        r.lease_until = None;
        r.due_at = None;
        r.retry = None;
        let last = r.steps;
        end_execution(&mut self.steps, run, last);
        Ok(())
    }

    fn set_run_timeout(&mut self, function: &str, seconds: u32) -> Result<(), String> {
        let f = self
            .functions
            .get_mut(function)
            .ok_or_else(|| format!("no function {function:?}"))?;
        f.definition.run_timeout_seconds = Some(seconds);
        Ok(())
    }

    fn set_step_timeout(&mut self, function: &str, seconds: u32) -> Result<(), String> {
        let f = self
            .functions
            .get_mut(function)
            .ok_or_else(|| format!("no function {function:?}"))?;
        f.definition.step_timeout_seconds = Some(seconds);
        Ok(())
    }

    fn set_step_deadline(
        &mut self,
        run: RunId,
        position: u32,
        deadline: Timestamp,
    ) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        let (steps, execution) = (r.steps, r.execution);
        let step = open_step(&mut self.steps, run, position)?;
        if position != steps || step.execution != execution || step.deadline.is_some() {
            return Err(format!(
                "step {position} of {run} is not the last, begun by this execution, without a deadline"
            ));
        }
        step.deadline = Some(deadline);
        Ok(())
    }

    fn time_out(&mut self, run: RunId) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        if r.status != Status::Queued {
            return Err(format!("run {run} is not queued"));
        }
        r.timed_out = true;
        Ok(())
    }

    fn set_deadline(&mut self, run: RunId, deadline: Timestamp) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        if r.status != Status::Queued || r.deadline.is_some() {
            return Err(format!("run {run} is not queued without a deadline"));
        }
        r.deadline = Some(deadline);
        Ok(())
    }

    fn begin_step(&mut self, run: RunId, step: &Step) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        let key = (run.to_string(), step.position);
        if let Some(begun) = self.steps.get_mut(&key) {
            // Begun again: open, and only its execution changes.
            if begun.resolved() || begun.name != step.name {
                return Err(format!(
                    "step {} has an outcome or another name",
                    step.position
                ));
            }
            begun.execution = step.execution;
            begun.deadline = None;
        } else if step.position <= r.steps {
            return Err(format!("step {} is counted but missing", step.position));
        } else {
            self.steps.insert(
                key,
                Step {
                    failures: 0,
                    output: None,
                    error: None,
                    sleep_until: None,
                    deadline: None,
                    ..step.clone()
                },
            );
        }
        r.steps = step.position;
        r.step = Some(step.name.clone());
        Ok(())
    }

    fn complete_step(&mut self, run: RunId, position: u32, output: &[u8]) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        let step = open_step(&mut self.steps, run, position)?;
        step.output = Some(output.to_vec());
        r.step = None;
        r.lost_leases = 0;
        Ok(())
    }

    fn fail_step(
        &mut self,
        run: RunId,
        position: u32,
        error: &RunError,
        counts: bool,
    ) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        let step = open_step(&mut self.steps, run, position)?;
        step.error = Some(error.clone());
        step.failures += u32::from(counts);
        r.step = None;
        r.lost_leases = 0;
        r.error = Some(error.clone());
        Ok(())
    }

    fn retry(
        &mut self,
        run: RunId,
        error: &RunError,
        due_at: Timestamp,
        target: RetryTarget,
    ) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        match target {
            RetryTarget::Step(position) => {
                open_step(&mut self.steps, run, position)?.failures += 1;
            }
            RetryTarget::Body => r.body_failures += 1,
        }
        r.status = Status::Queued;
        r.lease_until = None;
        r.due_at = Some(due_at);
        r.error = Some(error.clone());
        r.lost_leases = 0;
        r.retry = Some(target);
        let last = r.steps;
        end_execution(&mut self.steps, run, last);
        Ok(())
    }

    fn terminal_failure_reported(&mut self, run: RunId, body: bool) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        r.body_failures += u32::from(body);
        r.lost_leases = 0;
        Ok(())
    }

    fn complete_run(&mut self, run: RunId, output: &[u8], at: Timestamp) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        r.status = Status::Completed;
        r.output = Some(output.to_vec());
        r.ended_at = Some(at);
        r.lease_until = None;
        Ok(())
    }

    fn relabel(&mut self, run: RunId, code: &str, ended: Option<Timestamp>) -> Result<(), String> {
        let r = stored_run(&mut self.runs, run)?;
        if let Some(at) = ended {
            if r.status != Status::Running {
                return Err(format!("run {run} is not running"));
            }
            r.status = Status::Queued;
            r.due_at = Some(at);
            r.lease_until = None;
            r.relabelled = true;
        }
        r.code = code.to_owned();
        r.lost_leases = 0;
        if ended.is_some() {
            let last = r.steps;
            end_execution(&mut self.steps, run, last);
        }
        Ok(())
    }

    fn start_key(&mut self, key: &str, run: RunId) -> Result<(), String> {
        match self.start_keys.entry(key.to_owned()) {
            std::collections::btree_map::Entry::Occupied(_) => {
                Err(format!("start key {key:?} is already taken"))
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(run);
                Ok(())
            }
        }
    }

    fn journal(
        &mut self,
        run: RunId,
        at: Timestamp,
        by: &Emitter,
        entry: &Recorded,
    ) -> Result<(), String> {
        let rows = self.journals.entry(run.to_string()).or_default();
        let number = u32::try_from(rows.len() + 1).map_err(|e| e.to_string())?;
        rows.push(JournalRow {
            number,
            at,
            by: by.clone(),
            recorded: entry.clone(),
        });
        Ok(())
    }
}

/// The run's execution ends, in any way: its open step, its last, keeps no deadline (D175, D178).
fn end_execution(steps: &mut BTreeMap<(String, u32), Step>, run: RunId, last: u32) {
    if let Some(open) = steps
        .get_mut(&(run.to_string(), last))
        .filter(|s| s.output.is_none() && s.error.is_none())
    {
        open.deadline = None;
    }
}
