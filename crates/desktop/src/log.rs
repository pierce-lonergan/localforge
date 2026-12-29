//! A short log for finding out why the app did not start. It says what the app did, never
//! what is in a chat, because that can hold secrets.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static LOG: OnceLock<(Mutex<File>, Instant)> = OnceLock::new();

/// Start a new log in the data folder. Without one the app works as well.
pub fn start(dir: &Path) {
    let file = std::fs::create_dir_all(dir).and_then(|()| File::create(dir.join("desktop.log")));
    if let Ok(file) = file {
        let _ = LOG.set((Mutex::new(file), Instant::now()));
    }
    std::panic::set_hook(Box::new(|p| {
        // The message could quote a chat, so only the place is kept.
        let place = p.location().map(|l| format!("{}:{}", l.file(), l.line()));
        line(&format!("panic at {}", place.unwrap_or_default()));
    }));
}

/// Add a line with the time since the start.
pub fn line(text: &str) {
    if let Some((file, start)) = LOG.get() {
        let _ = writeln!(crate::lock(file), "{:9.3} {text}", start.elapsed().as_secs_f64());
    }
}
