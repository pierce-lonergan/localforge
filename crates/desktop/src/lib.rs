//! What the desktop app does behind its window. Nothing here needs Tauri, so it can be
//! tested without a window. `main.rs` connects it to the interface.

pub mod core;
pub mod log;
pub mod models;
pub mod settings;
pub mod update;

/// An error as a sentence for the user.
pub fn sentence(error: &anyhow::Error) -> String {
    let text = localforge::show::safe(&format!("{error:#}"));
    let mut chars = text.trim_end().chars();
    let mut out: String = chars.next().into_iter().flat_map(char::to_uppercase).chain(chars).collect();
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// The value even if another thread panicked while it held the lock.
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
