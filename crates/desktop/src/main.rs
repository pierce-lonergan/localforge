//! The LocalForge desktop app: a window for the interface in `ui`, and the commands it calls.

// Without this, Windows opens a console next to the window. Debug builds keep it for output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod updater;
mod window;

use localforge::{data, process, server};
use localforge_desktop::core::Core;
use localforge_desktop::log;
use std::sync::Arc;
use tauri::{Emitter, Manager, RunEvent};
use updater::Updates;

/// The channel for all events.
const CHANNEL: &str = "lf";

fn main() -> anyhow::Result<()> {
    // Both come first: this may be the copy of the app that only watches a model server.
    process::hide_windows();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == server::GUARD) {
        return server::guard(&args[1..]);
    }
    if let Err(e) = start() {
        give_up(&e.to_string());
    }
    Ok(())
}

/// Without a window nobody would see why nothing happens.
fn give_up(why: &str) -> ! {
    log::line(&format!("the window did not open: {why}"));
    let text = format!(
        "LocalForge could not open its window. Restart the computer and try again. If that does not help, \
         install the Microsoft Edge WebView2 Runtime again.\n\n{why}"
    );
    // On this thread the end of the failed window would close the message at once.
    let message = || rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("LocalForge").set_description(text).show();
    std::thread::scope(|s| s.spawn(message).join().ok());
    std::process::exit(1)
}

fn start() -> anyhow::Result<()> {
    let dir = data::data_dir()?;
    let app = tauri::Builder::default()
        // Must be the first plugin, so that a second copy ends before it does anything.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| window::bring_to_front(app)))
        .plugin(window::remember_place())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            log::start(&dir);
            log::line(&format!("version {}", app.package_info().version));
            let handle = app.handle().clone();
            let core = Arc::new(Core::new(&dir, Box::new(move |event| {
                let _ = handle.emit(CHANNEL, event);
            })));
            if let Err(e) = window::open(app, &dir, core.settings().theme) {
                give_up(&e.to_string());
            }
            app.manage(Updates::start(app.handle().clone(), core.clone()));
            app.manage(core);
            Ok(())
        })
        .invoke_handler(commands::handler())
        .build(tauri::generate_context!())?;
    let mut by_user = false;
    app.run(move |app, event| match event {
        // The window was closed. This does not come when Windows shuts down, or when an
        // installer or the uninstaller ends the app. Another installer would then be cut off
        // while it replaces the program, or get in the way of the first.
        RunEvent::ExitRequested { .. } => by_user = true,
        RunEvent::Exit => {
            // The window is gone by now, so nobody waits for this.
            app.state::<Arc<Core>>().close();
            log::line("closed");
            if by_user {
                app.state::<Arc<Updates>>().install_at_the_end();
            }
        }
        _ => {}
    });
    Ok(())
}
