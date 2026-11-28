//! An entry's encoding in a record: its kind byte, then its fields, binary and length-prefixed, as
//! the ledger encodes an event. Kind 0 is the ledger's own, an event (D112). A kind's fields never
//! change once a log may hold it: a new field is a new kind, and the old one still decodes.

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
/// A start's idempotency key and the run it names.
const START_KEY: u8 = 14;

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
            e.byte(STEP_FAILED);
            e.run(*run);
            e.u32(*position);
            e.error(error);
            // Whether a step follows: the error's own, which `decide` always names.
            e.byte(u8::from(error.step.is_some()));
            e.step(error);
        }
        Entry::RunFailed(RunFailed { run, error }) => {
            e.byte(if error.step.is_some() {
                RUN_FAILED_AT_STEP
            } else {
                RUN_FAILED
            });
            e.run(*run);
            e.error(error);
            e.step(error);
        }
        Entry::StartKey { key, run } => {
            e.byte(START_KEY);
            e.bytes(key.as_bytes());
            e.run(*run);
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

    fn error(&mut self, error: &RunError) {
        self.bytes(error.code.as_bytes());
        self.bytes(error.message.as_bytes());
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
        STEP_COMPLETED => Entry::StepCompleted {
            run: d.run()?,
            position: d.u32()?,
            output: d.bytes()?.to_vec(),
        },
        RUN_COMPLETED => Entry::RunCompleted(RunCompleted {
            run: d.run()?,
            output: d.bytes()?.to_vec(),
        }),
        RUN_FAILED => Entry::RunFailed(RunFailed {
            run: d.run()?,
            error: d.error(false)?,
        }),
        RUN_FAILED_AT_STEP => Entry::RunFailed(RunFailed {
            run: d.run()?,
            error: d.error(true)?,
        }),
        STEP_FAILED => Entry::StepFailed {
            run: d.run()?,
            position: d.u32()?,
            error: {
                let (code, message) = (d.text()?, d.text()?);
                let at_step = match d.byte()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                RunError {
                    code,
                    message,
                    step: d.step(at_step)?,
                }
            },
        },
        START_KEY => Entry::StartKey {
            key: d.text()?,
            run: d.run()?,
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

    fn error(&mut self, at_step: bool) -> Option<RunError> {
        Some(RunError {
            code: self.text()?,
            message: self.text()?,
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
