//! Runs, chats, notes and the model server behind the interface.

use crate::lock;
use crate::settings::{self, Model, Settings};
use anyhow::{Context, Result, anyhow, bail, ensure};
use localforge::agent::{Agent, Options, Outcome};
use localforge::approval::Approvals;
use localforge::chat::{self, Conversation, Entry, Shown};
use localforge::data::{embedder, open_store, project_name};
use localforge::event::{Event, State};
use localforge::llm::Client;
use localforge::notes::{self, Added, Note};
use localforge::plan::{Gpu, Plan, Shape, gpu};
use localforge::server::{Launch, Server, find_binary};
use localforge::stop::Stop;
use localforge::tools::Tools;
use localforge_memory::estimate_tokens;
use localforge_memory::recall::DEFAULT_BUDGET;
use localforge_memory::store::{AtomKind, Store};
use serde::Serialize;
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const MAX_TEXT: usize = 200_000;
const MAX_STEPS: usize = 40;
/// How long closing the app waits for a run to end.
const CLOSE_LIMIT: Duration = Duration::from_secs(8);

/// Takes events for the interface.
pub type Emit = Box<dyn Fn(Value) + Send + Sync>;

pub struct Core {
    file: PathBuf,
    settings: Mutex<Settings>,
    run: Mutex<Slot>,
    /// Told when a run ends.
    ended: Condvar,
    approvals: Approvals,
    /// Kept between runs, because loading a model can take minutes.
    server: Mutex<Option<Kept>>,
    /// The chat of the last run. Its prompt is still in the cache of the server.
    open: Mutex<Option<Open>>,
    emit: Emit,
}

/// One run at a time in the whole app.
#[derive(Default)]
struct Slot {
    run: Option<Run>,
    /// The app is about to end, so no new run may start.
    closing: bool,
}

struct Run {
    chat: String,
    /// The folder as the interface knows it, and its real path.
    project: PathBuf,
    root: PathBuf,
    text: String,
    stop: Stop,
    /// The latest status and the open question, for a page that is loaded again.
    status: Option<Value>,
    ask: Option<Value>,
}

struct Kept {
    launch: LaunchKey,
    server: Server,
    n_ctx: usize,
    vram: u64,
}

/// The settings that a model server was started with.
#[derive(PartialEq, Clone)]
struct LaunchKey {
    model: PathBuf,
    ctx: u64,
    bin: Option<PathBuf>,
}

struct Open {
    root: PathBuf,
    n_ctx: usize,
    chat: Conversation,
}

/// A place to send requests to.
struct Connection {
    client: Client,
    n_ctx: usize,
    name: String,
}

#[derive(Debug, Serialize)]
pub struct ModelPlan {
    pub layers: usize,
    pub gpu_layers: usize,
    pub vram: u64,
    pub cpu_weights: u64,
    pub kv: u64,
    pub free_vram: u64,
}

#[derive(Debug, Serialize)]
pub struct System {
    pub ram_total: u64,
    pub ram_free: u64,
    pub gpu: Option<GpuInfo>,
    pub server: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
pub struct GpuInfo {
    pub name: String,
    pub total: u64,
    pub free: u64,
}

impl Core {
    /// Reads the settings from `dir`.
    pub fn new(dir: &Path, emit: Emit) -> Self {
        let file = dir.join("settings.json");
        Self {
            settings: Mutex::new(Settings::load(&file)),
            file,
            run: Mutex::default(),
            ended: Condvar::new(),
            approvals: Approvals::default(),
            server: Mutex::default(),
            open: Mutex::default(),
            emit,
        }
    }

    pub fn emit(&self, event: Value) {
        (self.emit)(event);
    }

    // ---- Settings and models ----

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn save_settings(&self, new: Settings) -> Result<Settings> {
        let saved = {
            let mut settings = lock(&self.settings);
            let new = new.tidy();
            new.check(&settings)?;
            new.save(&self.file)?;
            *settings = new;
            settings.clone()
        };
        self.drop_old_server(&saved);
        Ok(saved)
    }

    /// Stop a server that no longer fits the settings. One in use is dealt with after its run.
    fn drop_old_server(&self, settings: &Settings) {
        let slot = lock(&self.run);
        let old = if slot.run.is_none() { self.take_old_server(settings) } else { None };
        // Stopping takes a moment, so not while the lock is held.
        drop(slot);
        drop(old);
    }

    fn take_old_server(&self, settings: &Settings) -> Option<Kept> {
        lock(&self.server).take_if(|kept| Some(&kept.launch) != LaunchKey::new(settings).as_ref())
    }

    pub fn plan(&self, path: &Path, ctx: u64) -> Result<ModelPlan> {
        settings::check_model(path)?;
        let shape = Shape::from_gguf(&localforge::gguf::Gguf::open(path)?)?;
        // Our own server makes room when another model is started.
        let ours = lock(&self.server).as_ref().map_or(0, |kept| kept.vram);
        let free = gpu().map_or(0, |g| (g.free + ours).min(g.total));
        let ctx = Settings { ctx, ..Settings::default() }.tidy().ctx;
        let Plan { layers, gpu_layers, vram, cpu_weights, kv, .. } = Plan::new(&shape, free, ctx);
        // The planner counts the output head as a layer.
        Ok(ModelPlan { layers, gpu_layers: gpu_layers.saturating_sub(1), vram, cpu_weights, kv, free_vram: free })
    }

    pub fn system(&self) -> System {
        let mut ram = sysinfo::System::new();
        ram.refresh_memory();
        System {
            ram_total: ram.total_memory(),
            ram_free: ram.available_memory(),
            gpu: gpu().map(|Gpu { name, total, free }| GpuInfo { name, total, free }),
            server: find_binary(self.settings().server.as_deref()),
        }
    }

    // ---- Chats and notes ----

    pub fn chats(&self, project: &Path) -> Result<Vec<Entry>> {
        chat::list(&store(&settings::project_dir(project)?)?)
    }

    pub fn chat(&self, project: &Path, id: &str) -> Result<Shown> {
        check_id(id)?;
        let root = settings::project_dir(project)?;
        let shown = chat::load(&store(&root)?, id);
        // While the model is loading, the ledger does not know a new chat yet.
        let slot = lock(&self.run);
        let run = slot.run.as_ref().filter(|r| r.chat == id && r.root == root);
        shown.or_else(|e| run.map(|r| Shown { id: id.to_owned(), title: chat::title(&r.text), items: vec![] }).ok_or(e))
    }

    pub fn notes(&self, project: &Path, query: Option<&str>) -> Result<Vec<Note>> {
        let root = settings::project_dir(project)?;
        let query = query.map(|q| q.chars().take(500).collect::<String>());
        notes::list(&store(&root)?, &project_name(&root), &root, query.as_deref())
    }

    pub fn add_note(&self, project: &Path, kind: AtomKind, text: &str) -> Result<Added> {
        let root = settings::project_dir(project)?;
        let text = text.trim();
        ensure!(!text.is_empty(), "the note is empty");
        ensure!(estimate_tokens(text) <= DEFAULT_BUDGET, "the note is too long for the agent to use. Split it into shorter ones");
        notes::add(&mut store(&root)?, &project_name(&root), &root, kind, text, &embedder())
    }

    pub fn forget_note(&self, project: &Path, id: &str) -> Result<()> {
        let root = settings::project_dir(project)?;
        notes::forget(&mut store(&root)?, &project_name(&root), id)
    }

    pub fn restore_note(&self, project: &Path, id: &str) -> Result<Note> {
        let root = settings::project_dir(project)?;
        notes::restore(&mut store(&root)?, &project_name(&root), &root, id)
    }

    // ---- Runs ----

    /// Start a run in the background and return its chat. Events tell the rest.
    pub fn send(self: &Arc<Self>, project: &Path, chat: Option<String>, text: String) -> Result<String> {
        let root = settings::project_dir(project)?;
        ensure!(!text.trim().is_empty(), "the message is empty");
        ensure!(text.chars().count() <= MAX_TEXT, "the message is too long");
        let settings = self.settings();
        ensure!(settings.model.is_some(), "choose a model first");
        let id = chat.map_or_else(chat::new_id, Ok)?;
        check_id(&id)?;

        let stop = Stop::default();
        {
            let mut slot = lock(&self.run);
            ensure!(!slot.closing, "LocalForge is closing");
            ensure!(slot.run.is_none(), "LocalForge is still working. Wait until it is done, or stop it first");
            slot.run = Some(Run {
                chat: id.clone(), project: project.to_owned(), root: root.clone(), text: text.clone(), stop: stop.clone(),
                status: None, ask: None,
            });
        }
        let (this, chat, project) = (self.clone(), id.clone(), project.to_owned());
        let run = move || {
            let work = || this.work(&project, &root, &chat, &text, &stop, &settings);
            let result = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("something went wrong inside LocalForge")));
            // The interface may send the next message as soon as it hears about the end.
            this.end_run();
            this.emit(Event::status(State::Idle).for_chat(&chat));
            let mut end = Event::ending(&result);
            if let Event::Error { text, .. } = &mut end {
                *text = crate::as_sentence(text);
            }
            this.emit(end.for_chat(&chat));
        };
        if let Err(e) = std::thread::Builder::new().name("run".into()).spawn(run) {
            lock(&self.run).run = None;
            bail!("the run could not start: {e}");
        }
        Ok(id)
    }

    /// Make room for the next run. The model may have been changed during this one, and the
    /// old server has to be gone before a new one is planned.
    fn end_run(&self) {
        loop {
            let mut slot = lock(&self.run);
            let old = self.take_old_server(&self.settings());
            if old.is_none() {
                slot.run = None;
                break;
            }
            drop(slot);
            drop(old);
        }
        self.ended.notify_all();
    }

    /// Pass on an event of the run, and keep what a page that is loaded again has to know.
    fn tell(&self, chat: &str, event: &Event) {
        let v = event.for_chat(chat);
        if let Some(run) = &mut lock(&self.run).run {
            match event {
                Event::Status { .. } => run.status = Some(v.clone()),
                Event::Ask { .. } => run.ask = Some(v.clone()),
                Event::Answered { .. } => run.ask = None,
                _ => {}
            }
        }
        self.emit(v);
    }

    /// Tell a page that was just loaded what is going on. Without this, nobody could answer a
    /// question that the page before it was asked, and the run would wait for ever.
    pub fn tell_again(&self) {
        let events = lock(&self.run).run.as_ref().map(|r| (r.project.to_string_lossy().into_owned(), [r.status.clone(), r.ask.clone()]));
        let Some((project, events)) = events else { return };
        for mut e in events.into_iter().flatten() {
            e["project"] = project.as_str().into();
            self.emit(e);
        }
    }

    fn work(self: &Arc<Self>, project: &Path, root: &Path, id: &str, text: &str, stop: &Stop, settings: &Settings) -> Result<Outcome> {
        let events = || {
            let (this, id) = (self.clone(), id.to_owned());
            move |e: Event| this.tell(&id, &e)
        };
        // Commands start in the folder as the user knows it. For a network drive the real path
        // has no letter, and `cmd` would go to the Windows folder instead.
        let mut tools = Tools::new(project, self.approvals.approver(stop.clone(), events()))?;
        tools.stop = stop.clone();
        let mut store = store(root)?;
        let connection = self.connect(settings, stop, &mut events())?;
        let n_ctx = connection.n_ctx;
        let mut open = self.conversation(&store, root, id, n_ctx)?;
        let result = Agent {
            client: &connection.client,
            store: &mut store,
            embedder: &embedder(),
            tools: &mut tools,
            project: project_name(root),
            options: Options {
                model: connection.name,
                n_ctx,
                max_steps: MAX_STEPS,
                // The prompt gets what the reply leaves free.
                max_output: (n_ctx / 4).min(4096) as u32,
                temperature: settings.temperature,
            },
            on_event: Box::new(events()),
        }
        .run(&mut open.chat, text);
        *lock(&self.open) = Some(open);
        result
    }

    /// The server for the model in the settings: the one from the last run if it still fits
    /// and lives, or a new one.
    fn connect(&self, settings: &Settings, stop: &Stop, on_event: &mut dyn FnMut(Event)) -> Result<Connection> {
        if let Some(Model::Url { url, name }) = &settings.model {
            let name = if name.trim().is_empty() { "default" } else { name };
            let client = Client::new(url, None, false)?;
            return Ok(Connection { client, n_ctx: settings.ctx as usize, name: name.to_owned() });
        }
        let launch = LaunchKey::new(settings).context("choose a model first")?;
        let old = lock(&self.server).take();
        let kept = match old {
            Some(kept) if kept.launch == launch && kept.server.client.healthy() => kept,
            old => {
                // First, because the plan for the new one looks at the free memory.
                drop(old);
                on_event(Event::Status { state: State::LoadingModel, seconds: Some(0) });
                let start = Launch::new(&launch.model, launch.ctx, launch.bin.as_deref())?;
                let server = start.start(stop, on_event)?;
                Kept { launch, server, n_ctx: start.plan.ctx as usize, vram: start.plan.vram }
            }
        };
        let connection = Connection { client: kept.server.client.clone(), n_ctx: kept.n_ctx, name: "default".into() };
        *lock(&self.server) = Some(kept);
        Ok(connection)
    }

    /// The chat of the last run as it is, or the one with this id from the ledger. If the
    /// ledger does not know it, its first run ended before the model was loaded.
    fn conversation(&self, store: &Store, root: &Path, id: &str, n_ctx: usize) -> Result<Open> {
        let fits = |o: &mut Open| o.root == root && o.n_ctx == n_ctx && o.chat.id == id;
        if let Some(open) = lock(&self.open).take_if(fits) {
            return Ok(open);
        }
        let chat = if store.turns(id)?.is_empty() {
            Conversation::new(id, root, n_ctx)
        } else {
            Conversation::open(store, id, root, n_ctx)?
        };
        Ok(Open { root: root.to_owned(), n_ctx, chat })
    }

    /// Stop the run of this chat, if there is one.
    pub fn stop(&self, chat: &str) {
        let stop = lock(&self.run).run.as_ref().filter(|r| r.chat == chat).map(|r| r.stop.clone());
        if let Some(stop) = stop {
            stop.set();
        }
    }

    pub fn answer(&self, ask: u64, allow: bool) {
        self.approvals.answer(ask, allow);
    }

    // ---- The end ----

    /// Get ready for a restart, but only if nothing is running.
    pub fn close_if_idle(&self) -> bool {
        {
            let mut slot = lock(&self.run);
            if slot.run.is_some() {
                return false;
            }
            slot.closing = true;
        }
        drop(lock(&self.server).take());
        true
    }

    /// Go on after a restart that did not happen.
    pub fn reopen(&self) {
        lock(&self.run).closing = false;
    }

    /// Stop everything. The guard ends the model server even if a run takes too long to stop.
    pub fn close(&self) {
        let mut slot = lock(&self.run);
        slot.closing = true;
        if let Some(run) = &slot.run {
            run.stop.set();
        }
        let start = Instant::now();
        while slot.run.is_some() && start.elapsed() < CLOSE_LIMIT {
            slot = self.ended.wait_timeout(slot, Duration::from_millis(100)).unwrap_or_else(|p| p.into_inner()).0;
        }
        drop(slot);
        drop(lock(&self.server).take());
    }
}

impl LaunchKey {
    fn new(s: &Settings) -> Option<Self> {
        match &s.model {
            Some(Model::File { file }) => Some(Self { model: file.clone(), ctx: s.ctx, bin: s.server.clone() }),
            _ => None,
        }
    }
}

fn store(root: &Path) -> Result<Store> {
    open_store(root, &embedder()).context("the notes of this project could not be opened")
}

/// Ids are made by the app, so anything else is a mistake.
fn check_id(id: &str) -> Result<()> {
    let ok = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ensure!(ok, "this chat was not found");
    Ok(())
}
