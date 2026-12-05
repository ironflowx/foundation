//! An entry's encoding in a record: its kind byte, then its fields, binary and length-prefixed, as
//! the ledger encodes an event. Kinds 0 and 20 are the ledger's own, an event and an event with a
//! content type (D112, D138). A kind's fields never change once a log may hold it: a new field is
//! a new kind, and the old one still decodes.

use ironflowx_core::{RunId, Timestamp};

use crate::{Definition, Entry, Origin, RunCompleted, RunError, RunFailed, StepRef, Stored};

const FUNCTION_PUT: u8 = 1;
const RUN_CREATED: u8 = 2;
const CLAIMED: u8 = 3;
const STEP_BEGAN: u8 = 4;
const STEP_COMPLETED: u8 = 5;
const RUN_COMPLETED: u8 = 6;
const LEASE_RENEWED: u8 = 7;
const LEASE_LOST: u8 = 8;
const RELEASED: u8 = 9;
/// A run's failure whose error names no step.
const RUN_FAILED: u8 = 10;
/// A run an event created: kind 2's fields with its event's ID in place of an input, so a run
/// created with an input keeps the encoding kind 2 had before events created runs.
const RUN_TRIGGERED: u8 = 11;
const STEP_FAILED: u8 = 12;
/// A run's failure whose error names a step.
const RUN_FAILED_AT_STEP: u8 = 13;
const STEP_FAILED_WITHOUT_CODE: u8 = 14;
const RUN_FAILED_WITHOUT_CODE: u8 = 15;
const RETRY_SCHEDULED: u8 = 16;
const BODY_FAILED: u8 = 17;
const STEP_FAILURE_REPORTED: u8 = 18;
/// A start's idempotency key and the run it names.
const START_KEY: u8 = 19;
const RUN_FORKED: u8 = 21;
/// A relabel: the run, its label before and after, and whether it ended an execution. Kind 21 is
/// the fork's (O19).
const RUN_RELABELLED: u8 = 22;
/// A function's timeouts: its name, then a step timeout and a run timeout, each optional (T13).
const FUNCTION_TIMEOUTS: u8 = 23;
/// A run's deadline: the run and the time.
const RUN_DEADLINE: u8 = 24;
/// A begin's deadline: the run, the step's position and the time.
const STEP_DEADLINE: u8 = 25;
/// A sleep: the run, the step's position and the due time.
const SLEEP_SCHEDULED: u8 = 26;

/// Appends `entry` to `out`, led by its kind byte.
pub fn encode(Stored(entry): &Stored, out: &mut Vec<u8>) {
    let mut e = Enc(out);
    match entry {
        Entry::FunctionPut(d) => {
            e.byte(FUNCTION_PUT);
            e.bytes(d.name.as_bytes());
            e.bytes(d.code.as_bytes());
            e.u32(len(d.triggers.len()));
            for trigger in &d.triggers {
                e.bytes(trigger.as_bytes());
            }
            for field in [d.max_attempts, d.first_delay_seconds, d.max_delay_seconds] {
                e.opt_u32(field);
            }
        }
        Entry::FunctionTimeouts {
            function,
            step,
            run,
        } => {
            e.byte(FUNCTION_TIMEOUTS);
            e.bytes(function.as_bytes());
            e.opt_u32(*step);
            e.opt_u32(*run);
        }
        Entry::RunDeadline { run, deadline } => {
            e.byte(RUN_DEADLINE);
            e.run(*run);
            e.time(*deadline);
        }
        Entry::StepDeadline {
            run,
            position,
            deadline,
        } => {
            e.byte(STEP_DEADLINE);
            e.run(*run);
            e.u32(*position);
            e.time(*deadline);
        }
        Entry::RunForked(crate::RunForked {
            run,
            sequence,
            function,
            code,
            source,
            origins,
        }) => {
            e.byte(RUN_FORKED);
            e.0.extend_from_slice(&run.to_bytes());
            e.0.extend_from_slice(&sequence.to_le_bytes());
            e.bytes(function.as_bytes());
            e.bytes(code.as_bytes());
            e.0.extend_from_slice(&source.run_id.to_bytes());
            e.u32(source.step);
            for range in origins {
                e.u32(range.through);
                e.0.extend_from_slice(&range.origin.to_bytes());
            }
        }
        Entry::RunCreated {
            run,
            sequence,
            function,
            code,
            origin,
        } => {
            e.byte(match origin {
                Origin::Input(_) => RUN_CREATED,
                Origin::Event(_) => RUN_TRIGGERED,
            });
            e.run(*run);
            e.0.extend_from_slice(&sequence.to_le_bytes());
            e.bytes(function.as_bytes());
            e.bytes(code.as_bytes());
            match origin {
                Origin::Input(input) => e.bytes(input),
                Origin::Event(id) => e.bytes(id.to_string().as_bytes()),
            }
        }
        Entry::Claimed {
            run,
            execution,
            lease_until,
        } => {
            e.byte(CLAIMED);
            e.run(*run);
            e.u32(*execution);
            e.time(*lease_until);
        }
        Entry::LeaseRenewed { run, lease_until } => {
            e.byte(LEASE_RENEWED);
            e.run(*run);
            e.time(*lease_until);
        }
        Entry::LeaseLost { run, lost_leases } => {
            e.byte(LEASE_LOST);
            e.run(*run);
            e.u32(*lost_leases);
        }
        Entry::Released { run } => {
            e.byte(RELEASED);
            e.run(*run);
        }
        Entry::StepBegan {
            run,
            position,
            name,
            once,
            input,
            execution,
        } => {
            e.byte(STEP_BEGAN);
            e.run(*run);
            e.u32(*position);
            e.bytes(name.as_bytes());
            e.byte(u8::from(*once));
            match input {
                None => e.byte(0),
                Some(input) => {
                    e.byte(1);
                    e.bytes(input);
                }
            }
            e.u32(*execution);
        }
        Entry::SleepScheduled {
            run,
            position,
            due_at,
        } => {
            e.byte(SLEEP_SCHEDULED);
            e.run(*run);
            e.u32(*position);
            e.time(*due_at);
        }
        Entry::StepCompleted {
            run,
            position,
            output,
        } => {
            e.byte(STEP_COMPLETED);
            e.run(*run);
            e.u32(*position);
            e.bytes(output);
        }
        Entry::RunCompleted(RunCompleted { run, output }) => {
            e.byte(RUN_COMPLETED);
            e.run(*run);
            e.bytes(output);
        }
        Entry::StepFailed {
            run,
            position,
            error,
        } => {
            e.byte(if error.code.is_some() {
                STEP_FAILED
            } else {
                STEP_FAILED_WITHOUT_CODE
            });
            e.run(*run);
            e.u32(*position);
            e.error_text(error);
            e.optional_step(error);
        }
        Entry::RunFailed(RunFailed { run, error }) => {
            e.byte(match (&error.code, &error.step) {
                (None, _) => RUN_FAILED_WITHOUT_CODE,
                (Some(_), Some(_)) => RUN_FAILED_AT_STEP,
                (Some(_), None) => RUN_FAILED,
            });
            e.run(*run);
            e.error_text(error);
            if error.code.is_none() {
                e.optional_step(error);
            } else {
                e.step(error);
            }
        }
        Entry::RetryScheduled { run, error, due_at } => {
            e.byte(RETRY_SCHEDULED);
            e.run(*run);
            e.byte(u8::from(error.code.is_some()));
            e.error_text(error);
            e.optional_step(error);
            e.time(*due_at);
        }
        Entry::TerminalFailureReported { run, body } => {
            e.byte(if *body {
                BODY_FAILED
            } else {
                STEP_FAILURE_REPORTED
            });
            e.run(*run);
        }
        Entry::StartKey { key, run } => {
            e.byte(START_KEY);
            e.bytes(key.as_bytes());
            e.run(*run);
        }
        Entry::RunRelabelled {
            run,
            from,
            to,
            ended,
        } => {
            e.byte(RUN_RELABELLED);
            e.run(*run);
            e.bytes(from.as_bytes());
            e.bytes(to.as_bytes());
            e.byte(u8::from(*ended));
        }
    }
}

/// Execution rules bound every field they store, and the ledger's append cap bounds a record, so
/// every length fits.
fn len(n: usize) -> u32 {
    u32::try_from(n).expect("execution rules bound an entry's lengths")
}

struct Enc<'a>(&'a mut Vec<u8>);

impl Enc<'_> {
    fn byte(&mut self, b: u8) {
        self.0.push(b);
    }

    fn u32(&mut self, n: u32) {
        self.0.extend_from_slice(&n.to_le_bytes());
    }

    fn bytes(&mut self, b: &[u8]) {
        self.u32(len(b.len()));
        self.0.extend_from_slice(b);
    }

    fn opt_u32(&mut self, n: Option<u32>) {
        match n {
            None => self.byte(0),
            Some(n) => {
                self.byte(1);
                self.u32(n);
            }
        }
    }

    fn run(&mut self, run: RunId) {
        self.bytes(run.to_string().as_bytes());
    }

    fn time(&mut self, t: Timestamp) {
        self.0.extend_from_slice(&t.as_millis().to_le_bytes());
    }

    fn error_text(&mut self, error: &RunError) {
        if let Some(code) = &error.code {
            self.bytes(code.as_bytes());
        }
        self.bytes(error.message.as_bytes());
    }

    fn optional_step(&mut self, error: &RunError) {
        self.byte(u8::from(error.step.is_some()));
        self.step(error);
    }

    /// The step's position and name, if the error names one: the kind, or a byte before, says
    /// whether it does.
    fn step(&mut self, error: &RunError) {
        if let Some(step) = &error.step {
            self.u32(step.position);
            self.bytes(step.name.as_bytes());
        }
    }
}

/// Reads one entry from the front of `bytes` and moves past it; `None` if they do not begin with
/// an entry this format writes, kind 0 included. It reads back as a [`Stored`], which is folded,
/// never decided again.
pub fn decode(bytes: &mut &[u8]) -> Option<Stored> {
    let mut d = Dec(bytes);
    let entry = match d.byte()? {
        FUNCTION_PUT => {
            let name = d.text()?;
            let code = d.text()?;
            let count = d.u32()?;
            let mut triggers = Vec::new();
            for _ in 0..count {
                triggers.push(d.text()?);
            }
            Entry::FunctionPut(Definition {
                name,
                code,
                triggers,
                max_attempts: d.opt_u32()?,
                first_delay_seconds: d.opt_u32()?,
                max_delay_seconds: d.opt_u32()?,
                run_timeout_seconds: None,
                step_timeout_seconds: None,
            })
        }
        FUNCTION_TIMEOUTS => {
            let function = d.text()?;
            let (step, run) = (d.opt_u32()?, d.opt_u32()?);
            // Kind 23 holds at least one timeout, and each in range.
            let in_range = step.is_none_or(|s| crate::STEP_TIMEOUT_SECONDS.contains(&s))
                && run.is_none_or(|r| crate::RUN_TIMEOUT_SECONDS.contains(&r));
            if !in_range || (step.is_none() && run.is_none()) {
                return None;
            }
            Entry::FunctionTimeouts {
                function,
                step,
                run,
            }
        }
        RUN_DEADLINE => Entry::RunDeadline {
            run: d.run()?,
            deadline: d.time()?,
        },
        STEP_DEADLINE => Entry::StepDeadline {
            run: d.run()?,
            position: d.u32()?,
            deadline: d.time()?,
        },
        RUN_FORKED => {
            let run = RunId::from_bytes(d.take()?)?;
            let sequence = u64::from_le_bytes(d.take()?);
            let function = d.text()?;
            let code = d.text()?;
            let run_id = RunId::from_bytes(d.take()?)?;
            let step = d.u32()?;
            if !(1..=crate::MAX_STEPS + 1).contains(&step) || run == run_id {
                return None;
            }
            let mut origins = Vec::new();
            let mut last = 0;
            while last < step - 1 {
                let through = d.u32()?;
                if through <= last || through >= step {
                    return None;
                }
                let origin = RunId::from_bytes(d.take()?)?;
                if origin == run {
                    return None;
                }
                origins.push(crate::OriginRange { through, origin });
                last = through;
            }
            Entry::RunForked(crate::RunForked {
                run,
                sequence,
                function,
                code,
                source: crate::ForkSource { run_id, step },
                origins,
            })
        }
        kind @ (RUN_CREATED | RUN_TRIGGERED) => Entry::RunCreated {
            run: d.run()?,
            sequence: u64::from_le_bytes(d.take()?),
            function: d.text()?,
            code: d.text()?,
            origin: if kind == RUN_CREATED {
                Origin::Input(d.bytes()?.to_vec())
            } else {
                Origin::Event(d.text()?.parse().ok()?)
            },
        },
        CLAIMED => Entry::Claimed {
            run: d.run()?,
            execution: d.u32()?,
            lease_until: d.time()?,
        },
        LEASE_RENEWED => Entry::LeaseRenewed {
            run: d.run()?,
            lease_until: d.time()?,
        },
        LEASE_LOST => Entry::LeaseLost {
            run: d.run()?,
            lost_leases: d.u32()?,
        },
        RELEASED => Entry::Released { run: d.run()? },
        STEP_BEGAN => Entry::StepBegan {
            run: d.run()?,
            position: d.u32()?,
            name: d.text()?,
            once: match d.byte()? {
                0 => false,
                1 => true,
                _ => return None,
            },
            input: match d.byte()? {
                0 => None,
                1 => Some(d.bytes()?.to_vec()),
                _ => return None,
            },
            execution: d.u32()?,
        },
        SLEEP_SCHEDULED => Entry::SleepScheduled {
            run: d.run()?,
            position: d.u32()?,
            due_at: d.time()?,
        },
        STEP_COMPLETED => Entry::StepCompleted {
            run: d.run()?,
            position: d.u32()?,
            output: d.bytes()?.to_vec(),
        },
        RUN_COMPLETED => Entry::RunCompleted(RunCompleted {
            run: d.run()?,
            output: d.bytes()?.to_vec(),
        }),
        kind @ (RUN_FAILED | RUN_FAILED_AT_STEP | RUN_FAILED_WITHOUT_CODE) => {
            let run = d.run()?;
            let (code, message) = d.error_text(kind != RUN_FAILED_WITHOUT_CODE)?;
            let at_step = match kind {
                RUN_FAILED_WITHOUT_CODE => d.present()?,
                RUN_FAILED_AT_STEP => true,
                _ => false,
            };
            Entry::RunFailed(RunFailed {
                run,
                error: RunError {
                    code,
                    message,
                    step: d.step(at_step)?,
                },
            })
        }
        kind @ (STEP_FAILED | STEP_FAILED_WITHOUT_CODE) => Entry::StepFailed {
            run: d.run()?,
            position: d.u32()?,
            error: d.failure(kind == STEP_FAILED)?,
        },
        RETRY_SCHEDULED => {
            let run = d.run()?;
            let has_code = d.present()?;
            Entry::RetryScheduled {
                run,
                error: d.failure(has_code)?,
                due_at: d.time()?,
            }
        }
        kind @ (BODY_FAILED | STEP_FAILURE_REPORTED) => Entry::TerminalFailureReported {
            run: d.run()?,
            body: kind == BODY_FAILED,
        },
        START_KEY => Entry::StartKey {
            key: d.text()?,
            run: d.run()?,
        },
        RUN_RELABELLED => Entry::RunRelabelled {
            run: d.run()?,
            from: d.text()?,
            to: d.text()?,
            ended: match d.byte()? {
                0 => false,
                1 => true,
                _ => return None,
            },
        },
        _ => return None,
    };
    Some(Stored(entry))
}

struct Dec<'a, 'b>(&'b mut &'a [u8]);

impl<'a> Dec<'a, '_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        *self.0 = rest;
        Some(*head)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u32()?).ok()?;
        let (head, rest) = self.0.split_at_checked(len)?;
        *self.0 = rest;
        Some(head)
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    fn opt_u32(&mut self) -> Option<Option<u32>> {
        match self.byte()? {
            0 => Some(None),
            1 => self.u32().map(Some),
            _ => None,
        }
    }

    fn run(&mut self) -> Option<RunId> {
        std::str::from_utf8(self.bytes()?).ok()?.parse().ok()
    }

    fn time(&mut self) -> Option<Timestamp> {
        self.take()
            .map(|b| Timestamp::from_millis(i64::from_le_bytes(b)))
    }

    fn present(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn error_text(&mut self, has_code: bool) -> Option<(Option<String>, String)> {
        let code = if has_code { Some(self.text()?) } else { None };
        Some((code, self.text()?))
    }

    fn failure(&mut self, has_code: bool) -> Option<RunError> {
        let (code, message) = self.error_text(has_code)?;
        let at_step = self.present()?;
        Some(RunError {
            code,
            message,
            step: self.step(at_step)?,
        })
    }

    fn step(&mut self, at_step: bool) -> Option<Option<StepRef>> {
        if !at_step {
            return Some(None);
        }
        Some(Some(StepRef {
            position: self.u32()?,
            name: self.text()?,
        }))
    }
}
