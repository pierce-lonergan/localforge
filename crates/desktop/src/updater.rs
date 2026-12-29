//! Looks for new versions, downloads them and installs them when nothing is running.

use crate::window;
use anyhow::{Context, Result, ensure};
use localforge_desktop::core::Core;
use localforge_desktop::log;
use localforge_desktop::update::{NO_KEY, Progress, State, Status};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tauri::AppHandle;
use tauri::async_runtime::{self, Mutex as AsyncMutex};
use tauri_plugin_updater::{Error, Update, UpdaterExt};

/// Starting the app comes first.
const FIRST_LOOK: Duration = Duration::from_secs(8);
const NEXT_LOOK: Duration = Duration::from_secs(6 * 60 * 60);
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60 * 60);

pub struct Updates {
    app: AppHandle,
    core: Arc<Core>,
    /// This copy of the app can be updated.
    possible: bool,
    status: Mutex<Status>,
    /// Downloaded, and the signature is right.
    ready: Mutex<Option<(Update, Vec<u8>)>>,
    /// Held while looking and downloading.
    one: Arc<AsyncMutex<()>>,
    wake: Sender<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Updates {
    pub fn start(app: AppHandle, core: Arc<Core>) -> Arc<Self> {
        let (wake, woken) = channel();
        let this = Arc::new(Self {
            possible: has_key(&app) && is_installed(),
            app,
            core,
            status: Mutex::new(State::None.into()),
            ready: Mutex::default(),
            one: Arc::default(),
            wake,
        });
        if !this.on() {
            log::line("updates are off");
            this.tell(State::Off.into());
        }
        let looking = this.clone();
        std::thread::spawn(move || looking.look_again_and_again(&woken));
        this
    }

    fn look_again_and_again(self: Arc<Self>, woken: &Receiver<()>) {
        let mut wait = FIRST_LOOK;
        // Ends early if the setting is changed. The sender lives as long as `self`.
        loop {
            let _ = woken.recv_timeout(wait);
            async_runtime::block_on(self.clone().look(false));
            wait = NEXT_LOOK;
        }
    }

    fn on(&self) -> bool {
        self.possible && self.core.settings().auto_update
    }

    fn tell(&self, status: Status) -> Status {
        let mut now = lock(&self.status);
        if *now != status {
            *now = status.clone();
            self.core.emit(status.event());
        }
        status
    }

    /// The user turned updates on or off.
    pub fn switched(&self) {
        if self.on() {
            self.tell(State::None.into());
            let _ = self.wake.send(());
        } else {
            lock(&self.ready).take();
            self.tell(State::Off.into());
        }
    }

    /// Look for a new version and start to download it. A failure is only told to a user who
    /// `asked`, because being offline is normal.
    pub async fn look(self: Arc<Self>, asked: bool) -> Status {
        if !self.on() {
            return self.tell(State::Off.into());
        }
        // Somebody else is at it, and events tell how it goes.
        let Ok(one) = self.one.clone().try_lock_owned() else { return lock(&self.status).clone() };
        let ready = lock(&self.ready).as_ref().map(|(update, _)| update.version.clone());
        if ready.is_none() {
            self.tell(State::Checking.into());
        }
        match self.newest().await {
            Ok(Some(update)) if ready.as_ref() != Some(&update.version) => {
                log::line(&format!("downloading version {}", update.version));
                let status = self.tell(Status::found(State::Downloading, &update.version, update.body.as_deref()));
                async_runtime::spawn(async move {
                    self.download(update, asked).await;
                    drop(one);
                });
                status
            }
            Ok(Some(_)) => self.settled(State::None),
            Ok(None) => {
                // A version that was taken back must not be installed.
                lock(&self.ready).take();
                self.settled(State::None)
            }
            Err(e) => self.failed(&e, asked),
        }
    }

    async fn newest(&self) -> Result<Option<Update>, Error> {
        // The plugin would hide the window before it starts the installer, and it would stay
        // hidden if that fails. If it works, the app ends right away.
        self.app.updater_builder().timeout(ANSWER_LIMIT).on_before_exit(|| {}).build()?.check().await
    }

    async fn download(&self, mut update: Update, asked: bool) {
        update.timeout = Some(DOWNLOAD_LIMIT);
        let status = |percent| Status { percent, ..Status::found(State::Downloading, &update.version, update.body.as_deref()) };
        let mut progress = Progress::default();
        let on_chunk = |bytes, total| {
            if let Some(percent) = progress.add(bytes, total).filter(|_| self.on()) {
                self.tell(status(Some(percent)));
            }
        };
        // This also checks the signature, and that it is for this version.
        match update.download(on_chunk, || {}).await {
            Ok(bytes) => {
                log::line(&format!("version {} is ready", update.version));
                *lock(&self.ready) = Some((update, bytes));
                self.settled(State::None);
            }
            Err(e) => {
                self.failed(&e, asked);
            }
        }
    }

    fn failed(&self, error: &Error, asked: bool) -> Status {
        log::line(&format!("no update: {error}"));
        self.settled(if asked { State::Failed } else { State::None })
    }

    /// Tell that a download is ready, or else this state. The setting may have changed.
    fn settled(&self, otherwise: State) -> Status {
        if !self.on() {
            lock(&self.ready).take();
            return self.tell(State::Off.into());
        }
        let ready = lock(&self.ready).as_ref().map(|(u, _)| Status::found(State::Ready, &u.version, u.body.as_deref()));
        self.tell(ready.unwrap_or(otherwise.into()))
    }

    /// Install and start the new version. The app ends in here if that works.
    pub fn install_now(&self) -> Result<()> {
        ensure!(lock(&self.ready).is_some(), "there is no update to install");
        ensure!(self.core.close_if_idle(), "LocalForge is still working. The update can be installed when it is done");
        let result = self.install(true);
        self.core.reopen();
        result
    }

    /// Install without a word when the app has closed. It does not start again.
    pub fn install_at_the_end(&self) {
        if self.on() && lock(&self.ready).is_some() {
            let _ = self.install(false);
        }
    }

    fn install(&self, restart: bool) -> Result<()> {
        let (update, bytes) = lock(&self.ready).take().context("there is no update to install")?;
        log::line(&format!("installing version {}, restart: {restart}", update.version));
        window::save_place(&self.app);
        let update = update.restart_after_install(restart);
        // On Windows this starts the installer and ends the app.
        if let Err(e) = update.install(&bytes) {
            log::line(&format!("not installed: {e}"));
            *lock(&self.ready) = Some((update, bytes));
            return Err(e).context("the update could not be installed");
        }
        if restart {
            self.app.restart();
        }
        Ok(())
    }
}

fn has_key(app: &AppHandle) -> bool {
    let key = app.config().plugins.0.get("updater").and_then(|u| u["pubkey"].as_str());
    key.is_some_and(|k| !k.is_empty() && k != NO_KEY)
}

/// An update installs the app for the user, which is no good for a copy that a developer
/// built or that somebody keeps in a folder.
fn is_installed() -> bool {
    !cfg!(windows) || std::env::current_exe().is_ok_and(|exe| exe.with_file_name("uninstall.exe").is_file())
}
