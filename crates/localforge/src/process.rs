//! Starts other programs, without a console window if this program has none itself.

use std::ffi::OsStr;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

static HIDDEN: AtomicBool = AtomicBool::new(false);

/// For a program without a console, where Windows would open one for each command. Call it
/// first, also before `server::guard`. In a terminal it would keep Ctrl-C from the commands.
pub fn hide_windows() {
    HIDDEN.store(true, Ordering::Relaxed);
}

pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    if HIDDEN.load(Ordering::Relaxed) {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    command
}
