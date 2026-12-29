//! A flag that ends a run from another thread.

use anyhow::{Result, bail};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Copies share one flag. It stays set, so each run needs a new one.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    set: AtomicBool,
    request: Mutex<Option<ureq::Agent>>,
}

/// The error of a run that the user stopped.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("stopped by the user")
    }
}

impl std::error::Error for Stopped {}

impl Stop {
    /// End the run. A request to the model is cut off, which also ends the server's work on it.
    pub fn set(&self) {
        self.0.set.store(true, Ordering::SeqCst);
        self.watch(None);
    }

    pub fn is_set(&self) -> bool {
        self.0.set.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_set() { bail!(Stopped) } else { Ok(()) }
    }

    /// The connections to close when the flag is set, in place of the ones before.
    pub(crate) fn watch(&self, request: Option<ureq::Agent>) {
        let mut slot = self.0.request.lock().unwrap_or_else(|p| p.into_inner());
        let old = std::mem::replace(&mut *slot, request);
        // `set` may have run before the new request was known here, or may be the caller.
        if self.is_set() {
            old.into_iter().chain(slot.take()).for_each(ureq::Agent::shutdown);
        }
    }
}
