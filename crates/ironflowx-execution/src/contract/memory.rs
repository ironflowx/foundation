use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Bound;

use ironflowx_core::{Emitter, EventId, RunId, Timestamp};

use crate::{
    Event, ExecutionTables, ExecutionView, Function, JournalEntry, JournalKind, ListedError, Noted,
    Origin, RetryTarget, Run, RunError, RunSummary, Status, Step,
};

/// A journal entry as the tables hold it: the [`Noted`] row `fold` passed, numbered and stamped.
/// `execution`, `attempt` and `lost_leases` mean what [`ExecutionTables::append_journal`] says,
/// for the kinds that have them.
///
/// [`ExecutionTables::append_journal`]: crate::ExecutionTables::append_journal
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRow {
    pub number: u64,
    pub at: Timestamp,
    pub by: Emitter,
    pub execution: u32,
    pub attempt: u32,
    pub lost_leases: Option<u32>,
    pub noted: Noted,
}

/// In-memory execution tables for this repository's tests.
#[derive(Default)]
pub struct MemoryTables {
    pub events: BTreeMap<String, Event>,
    pub functions: BTreeMap<String, Function>,
    pub runs: BTreeMap<String, Run>,
    pub steps: BTreeMap<(String, u32), Step>,
    pub start_keys: BTreeMap<String, RunId>,
    pub journal: BTreeMap<(String, u64), JournalRow>,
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

    fn step(&self, run: RunId, position: u32) -> Result<Step, String> {
        self.step_reads.set(self.step_reads.get() + 1);
        let step = self.steps.get(&(run.to_string(), position)).cloned();
        step.ok_or_else(|| format!("step {position} of {run} is lost"))
    }

    fn triggered(&self, event: &str) -> Result<Vec<(String, String)>, String> {
        let triggered = self
            .functions
            .values()
            .filter(|f| f.definition.triggers.iter().any(|t| t == event));
        let pair = |f: &Function| (f.definition.name.clone(), f.definition.code.clone());
        Ok(triggered.map(pair).collect())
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
        let protected = |r: &Run| {
            let length = i64::from(r.lease_seconds) * 1_000;
            Timestamp::from_millis(opened.as_millis().saturating_add(length))
        };
        let due_at = |r: &Run| match r.status {
            Status::Queued => r.due_at,
            Status::Running => r.lease_until.map(|d| d.max(protected(r))),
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

    fn journal(&self, run: RunId, after: u64, limit: u32) -> Result<Vec<JournalEntry>, String> {
        let id = run.to_string();
        let mut rows = self
            .journal
            .range((
                Bound::Excluded((id.clone(), after)),
                Bound::Included((id.clone(), u64::MAX)),
            ))
            .take(limit as usize)
            .peekable();
        let Some(r) = self.runs.get(&id) else {
            // As the SQL read: an entry it would read without its run is a lost row; none, no page.
            return match rows.peek() {
                None => Ok(Vec::new()),
                Some(_) => Err(format!("run {id} is lost")),
            };
        };
        let step = |position: u32| {
            let step = self.steps.get(&(id.clone(), position));
            step.ok_or_else(|| format!("step {position} of {id} is lost"))
        };
        let mut entries = Vec::new();
        for (_, row) in rows {
            // The stored execution, as the SQL read takes its column, never the noted one.
            let execution = row.execution;
            let kind = match row.noted.clone() {
                Noted::Created { code } => JournalKind::Created {
                    sequence: r.sequence,
                    function: r.function.clone(),
                    code,
                    origin: r.origin.clone(),
                },
                Noted::Claimed { lease_until, .. } => JournalKind::Claimed {
                    execution,
                    lease_until,
                    lost_leases: row.lost_leases,
                },
                Noted::Released => JournalKind::Released {
                    execution,
                    due_at: row.at,
                },
                Noted::StepBegan { position, .. } => {
                    let step = step(position)?;
                    JournalKind::StepBegan {
                        execution,
                        position,
                        name: step.name.clone(),
                        once: step.once,
                        input: step.input.clone(),
                    }
                }
                Noted::StepCompleted { position } => JournalKind::StepCompleted {
                    execution,
                    position,
                    output: step(position)?
                        .output
                        .clone()
                        .ok_or_else(|| format!("the output of step {position} is lost"))?,
                },
                Noted::StepFailed {
                    position,
                    error,
                    final_failure,
                    due_at,
                } => JournalKind::StepFailed {
                    execution,
                    position,
                    error,
                    attempt: row.attempt,
                    final_failure,
                    due_at,
                },
                Noted::BodyFailed { error, due_at } => JournalKind::BodyFailed {
                    execution,
                    error,
                    attempt: row.attempt,
                    due_at,
                },
                Noted::Completed => JournalKind::Completed {
                    execution,
                    output: r.output.clone().ok_or("the run's output is lost")?,
                },
                Noted::Failed { error, .. } => JournalKind::Failed {
                    execution,
                    error,
                    lost_leases: row.lost_leases,
                    body_failures: row.attempt,
                },
            };
            entries.push(JournalEntry {
                number: row.number,
                at: row.at,
                by: row.by.clone(),
                kind,
            });
        }
        Ok(entries)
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
        Ok(())
    }

    fn fail_run(&mut self, run: RunId, error: &RunError, at: Timestamp) -> Result<(), String> {
        let r = running_run(&mut self.runs, run)?;
        r.status = Status::Failed;
        r.error = Some(error.clone());
        r.ended_at = Some(at);
        r.lease_until = None;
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
        } else if step.position <= r.steps {
            return Err(format!("step {} is counted but missing", step.position));
        } else {
            self.steps.insert(
                key,
                Step {
                    failures: 0,
                    output: None,
                    error: None,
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

    fn append_journal(
        &mut self,
        run: RunId,
        at: Timestamp,
        by: &Emitter,
        noted: &Noted,
    ) -> Result<(), String> {
        let id = run.to_string();
        let r = self
            .runs
            .get(&id)
            .ok_or_else(|| format!("run {id} is lost"))?;
        let failures = |position| self.steps.get(&(id.clone(), position)).map(|s| s.failures);
        let attempt = match noted {
            Noted::StepFailed { position, .. } => {
                failures(*position).ok_or_else(|| format!("step {position} of {id} is lost"))? + 1
            }
            Noted::BodyFailed { .. } => r.body_failures + 1,
            Noted::Failed { .. } => r.body_failures,
            _ => 0,
        };
        let lost_leases = match noted {
            Noted::Claimed { .. } if r.status == Status::Running => Some(r.lost_leases),
            Noted::Failed {
                lost_leases: true, ..
            } => Some(r.lost_leases),
            _ => None,
        };
        let number = self
            .journal
            .range((id.clone(), 0)..=(id.clone(), u64::MAX))
            .next_back()
            .map_or(1, |((_, n), _)| n + 1);
        // A claim and a begin name their own execution; every other entry takes the run's.
        let execution = match noted {
            Noted::Claimed { execution, .. } | Noted::StepBegan { execution, .. } => *execution,
            _ => r.execution,
        };
        let row = JournalRow {
            number,
            at,
            by: by.clone(),
            execution,
            attempt,
            lost_leases,
            noted: noted.clone(),
        };
        self.journal.insert((id, number), row);
        Ok(())
    }
}
