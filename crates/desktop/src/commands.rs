//! What the page can call. The names and values are the ones in `ui/backend.js`.

use crate::updater::Updates;
use crate::window;
use localforge::chat::{Entry, Shown};
use localforge::notes::{Added, Note};
use localforge_desktop::core::{Core, ModelPlan, System};
use localforge_desktop::models::{Found, Places};
use localforge_desktop::settings::Settings;
use localforge_desktop::update::Status;
use localforge_desktop::{log, models, sentence};
use localforge_memory::store::AtomKind;
use rfd::AsyncFileDialog;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use tauri::ipc::Invoke;
use tauri::{AppHandle, State, WebviewWindow};

type Answer<T> = Result<T, String>;

pub fn handler() -> impl Fn(Invoke) -> bool + Send + Sync + 'static {
    let commands: fn(Invoke) -> bool = tauri::generate_handler![
        app_info, get_settings, save_settings, pick_folder, pick_model, find_models, plan_model, system_info,
        list_chats, load_chat, send, stop, answer, list_notes, add_note, forget_note, restore_note, check_update, install_update,
    ];
    move |invoke| {
        static FIRST: Once = Once::new();
        let name = invoke.message.command().to_owned();
        let known = commands(invoke);
        FIRST.call_once(|| log::line(&format!("the page called {name}")));
        known
    }
}

/// Do something that takes a while without holding up the window or other commands.
async fn work<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Answer<T> {
    let done = tauri::async_runtime::spawn_blocking(f).await;
    done.unwrap_or_else(|_| Err(anyhow::anyhow!("something went wrong inside LocalForge"))).map_err(|e| sentence(&e))
}

#[derive(Serialize)]
struct AppInfo {
    version: String,
    platform: &'static str,
}

#[tauri::command]
fn app_info(app: AppHandle) -> AppInfo {
    AppInfo { version: app.package_info().version.to_string(), platform: std::env::consts::OS }
}

/// The page asks for them when it starts and already listens, so it hears about a run that
/// began before it was loaded.
#[tauri::command]
fn get_settings(core: State<Arc<Core>>) -> Settings {
    core.tell_again();
    core.settings()
}

#[tauri::command]
async fn save_settings(app: AppHandle, core: State<'_, Arc<Core>>, updates: State<'_, Arc<Updates>>, settings: Settings) -> Answer<Settings> {
    let (core, updates) = (core.inner().clone(), updates.inner().clone());
    work(move || {
        let old = core.settings();
        let new = core.save_settings(settings)?;
        if new.theme != old.theme {
            window::set_theme(&app, new.theme);
        }
        if new.auto_update != old.auto_update {
            updates.switched();
        }
        Ok(new)
    })
    .await
}

#[tauri::command]
async fn pick_folder(window: WebviewWindow) -> Option<PathBuf> {
    let dialog = AsyncFileDialog::new().set_parent(&window).set_title("Choose a project folder");
    dialog.pick_folder().await.map(|f| f.path().to_owned())
}

#[tauri::command]
async fn pick_model(window: WebviewWindow) -> Option<PathBuf> {
    let dialog = AsyncFileDialog::new().set_parent(&window).set_title("Choose a model").add_filter("GGUF model", &["gguf"]);
    dialog.pick_file().await.map(|f| f.path().to_owned())
}

#[tauri::command]
async fn find_models() -> Answer<Vec<Found>> {
    work(|| Ok(models::find(&Places::of_this_user()))).await
}

#[tauri::command]
async fn plan_model(core: State<'_, Arc<Core>>, path: PathBuf, ctx: u64) -> Answer<ModelPlan> {
    let core = core.inner().clone();
    work(move || core.plan(&path, ctx)).await
}

#[tauri::command]
async fn system_info(core: State<'_, Arc<Core>>) -> Answer<System> {
    let core = core.inner().clone();
    work(move || Ok(core.system())).await
}

#[tauri::command]
async fn list_chats(core: State<'_, Arc<Core>>, project: PathBuf) -> Answer<Vec<Entry>> {
    let core = core.inner().clone();
    work(move || core.chats(&project)).await
}

#[tauri::command]
async fn load_chat(core: State<'_, Arc<Core>>, project: PathBuf, chat: String) -> Answer<Shown> {
    let core = core.inner().clone();
    work(move || core.chat(&project, &chat)).await
}

#[derive(Serialize)]
struct Sent {
    chat: String,
}

#[tauri::command]
async fn send(core: State<'_, Arc<Core>>, project: PathBuf, chat: Option<String>, text: String) -> Answer<Sent> {
    let core = core.inner().clone();
    work(move || Ok(Sent { chat: core.send(&project, chat, text)? })).await
}

#[tauri::command]
async fn stop(core: State<'_, Arc<Core>>, chat: String) -> Answer<()> {
    let core = core.inner().clone();
    work(move || {
        core.stop(&chat);
        Ok(())
    })
    .await
}

#[tauri::command]
fn answer(core: State<Arc<Core>>, ask: u64, allow: bool) {
    core.answer(ask, allow);
}

#[tauri::command]
async fn list_notes(core: State<'_, Arc<Core>>, project: PathBuf, query: Option<String>) -> Answer<Vec<Note>> {
    let core = core.inner().clone();
    work(move || core.notes(&project, query.as_deref())).await
}

#[tauri::command]
async fn add_note(core: State<'_, Arc<Core>>, project: PathBuf, kind: AtomKind, text: String) -> Answer<Added> {
    let core = core.inner().clone();
    work(move || core.add_note(&project, kind, &text)).await
}

#[tauri::command]
async fn forget_note(core: State<'_, Arc<Core>>, project: PathBuf, id: String) -> Answer<()> {
    let core = core.inner().clone();
    work(move || core.forget_note(&project, &id)).await
}

#[tauri::command]
async fn restore_note(core: State<'_, Arc<Core>>, project: PathBuf, id: String) -> Answer<Note> {
    let core = core.inner().clone();
    work(move || core.restore_note(&project, &id)).await
}

#[tauri::command]
async fn check_update(updates: State<'_, Arc<Updates>>) -> Answer<Status> {
    Ok(updates.inner().clone().look().await)
}

#[tauri::command]
async fn install_update(updates: State<'_, Arc<Updates>>) -> Answer<()> {
    let updates = updates.inner().clone();
    work(move || updates.install_now()).await
}
