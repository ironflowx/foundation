use std::sync::{Arc, Mutex};

use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::HostClock;
use tokio::sync::oneshot;

type Reading = (usize, oneshot::Sender<()>);

/// Signals the test once the engine's clock has been read a given number of times.
#[derive(Clone, Default)]
pub struct ClockWatch(Arc<Mutex<Option<Reading>>>);

impl ClockWatch {
    pub fn after(&self, readings: usize) -> oneshot::Receiver<()> {
        let (entered, waiting) = oneshot::channel();
        *self.0.lock().unwrap() = Some((readings, entered));
        waiting
    }
}

impl Clock for ClockWatch {
    fn now(&self) -> Timestamp {
        let mut registered = self.0.lock().unwrap();
        if let Some((readings, _)) = registered.as_mut() {
            *readings -= 1;
            if *readings == 0 {
                let (_, entered) = registered.take().unwrap();
                let _ = entered.send(());
            }
        }
        HostClock.now()
    }
}
