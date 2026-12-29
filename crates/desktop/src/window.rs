//! The one window of the app.

use localforge_desktop::log;
use localforge_desktop::place::{Area, fitted};
use localforge_desktop::settings::Theme;
use std::path::Path;
use std::time::Duration;
use tauri::plugin::TauriPlugin;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{App, AppHandle, Manager, PhysicalPosition, PhysicalSize, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

pub const MAIN: &str = "main";

/// The page background in `ui/app.css`. The window has it before the page is drawn.
const LIGHT: Color = Color(0xfb, 0xf9, 0xf4, 0xff);
const DARK: Color = Color(0x17, 0x15, 0x18, 0xff);

/// Whether it was visible is left out, because it is shown once the page is ready.
fn remembered() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

/// What the page's browser stores can be deleted at any time, so it is kept apart from the
/// notes. The uninstaller removes this folder.
fn cache_dir(data: &Path) -> std::path::PathBuf {
    data.with_file_name("dev.localforge.app")
}

pub fn remember_place() -> TauriPlugin<Wry> {
    tauri_plugin_window_state::Builder::default().with_state_flags(remembered()).build()
}

pub fn save_place(app: &AppHandle) {
    let _ = app.save_window_state(remembered());
}

pub fn open(app: &App, data: &Path, theme: Theme) -> tauri::Result<()> {
    let window = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::default())
        .title("LocalForge")
        .inner_size(1180.0, 780.0)
        // A screen of 1920x1080 at 200% has room for a height of about 460.
        .min_inner_size(720.0, 400.0)
        .center()
        .prevent_overflow()
        .visible(false)
        .theme(native(theme))
        .data_directory(cache_dir(data))
        .initialization_script(include_str!("keys.js"))
        .zoom_hotkeys_enabled(true)
        // The browser would keep what is typed into the fields, and offer it again.
        .general_autofill_enabled(false)
        // The page never leaves the app, whatever a file or a model puts on it.
        .on_navigation(is_ours)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_page_load(|window, page| {
            // A link that was refused also ends in this event.
            if page.event() == PageLoadEvent::Finished && !window.is_visible().unwrap_or(false) {
                log::line("page loaded");
                show(&window);
            }
        })
        .build()?;
    if let Err(e) = keep_on_screen(&window) {
        log::line(&format!("the place of the window is not known: {e}"));
    }
    paint(&window);
    let painted = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::ThemeChanged(_) = event {
            paint(&painted);
        }
    });
    // A page that does not load must not leave the user without a window.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        if !window.is_visible().unwrap_or(true) {
            log::line("the page did not load in time");
            show(&window);
        }
    });
    Ok(())
}

/// The remembered place can be on a screen that is gone, or be larger than the one that is left.
fn keep_on_screen(window: &WebviewWindow) -> tauri::Result<()> {
    if window.is_maximized()? {
        return Ok(());
    }
    let (at, outer, inner) = (window.outer_position()?, window.outer_size()?, window.inner_size()?);
    let area = |at: PhysicalPosition<i32>, size: PhysicalSize<u32>| Area {
        x: at.x.into(), y: at.y.into(), width: size.width.into(), height: size.height.into(),
    };
    let screens: Vec<Area> = window.primary_monitor()?.into_iter().chain(window.available_monitors()?)
        .map(|m| area(m.work_area().position, m.work_area().size)).collect();
    let Some(new) = fitted(area(at, outer), &screens) else { return Ok(()) };
    window.set_position(PhysicalPosition::new(new.x as i32, new.y as i32))?;
    // The size is set without the frame.
    let frame = (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height));
    window.set_size(PhysicalSize::new((new.width as u32).saturating_sub(frame.0), (new.height as u32).saturating_sub(frame.1)))
}

fn is_ours(url: &Url) -> bool {
    // Windows serves the page under the second name.
    url.scheme() == "tauri" || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"))
}

fn show(window: &WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

pub fn bring_to_front(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.unminimize();
        show(&window);
    }
}

pub fn set_theme(app: &AppHandle, theme: Theme) {
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.set_theme(native(theme));
        paint(&window);
    }
}

fn paint(window: &WebviewWindow) {
    let dark = matches!(window.theme(), Ok(tauri::Theme::Dark));
    let _ = window.set_background_color(Some(if dark { DARK } else { LIGHT }));
}

/// `None` follows the system.
fn native(theme: Theme) -> Option<tauri::Theme> {
    match theme {
        Theme::System => None,
        Theme::Light => Some(tauri::Theme::Light),
        Theme::Dark => Some(tauri::Theme::Dark),
    }
}
