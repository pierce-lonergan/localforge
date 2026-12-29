//! Runs, approvals and the model server, without a window.
//!
//! This program plays three parts, so it has its own `main`: the test, the guard of a model
//! server like the app itself, and a model server that gives scripted answers.

use localforge::server::{GUARD, guard};
use localforge_desktop::core::Core;
use localforge_desktop::settings::{Model, Settings, Theme};
use localforge_memory::store::AtomKind;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const INNER: &str = "--with-its-own-data-folder";

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some(GUARD) => guard(&args[1..]).unwrap(),
        Some("-m") => stand_in(&args),
        Some(INNER) => all(Path::new(&args[1])),
        _ => {
            // The data folder comes from the environment, which cannot change safely in here.
            let dir = tempfile::tempdir().unwrap();
            let mut inner = Command::new(std::env::current_exe().unwrap());
            inner.arg(INNER).arg(dir.path()).envs(["LOCALAPPDATA", "XDG_DATA_HOME", "HOME"].map(|k| (k, dir.path())));
            let ok = inner.status().unwrap().success();
            println!("test result: {}", if ok { "ok. 8 passed; 0 failed" } else { "FAILED" });
            std::process::exit(i32::from(!ok));
        }
    }
}

fn all(dir: &Path) {
    type Test = fn(&Path);
    let tests: [(&str, Test); 8] = [
        ("a command runs after a yes and not after a no", a_command_runs_after_a_yes_and_not_after_a_no),
        ("a stop ends a run that waits for an answer", a_stop_ends_a_run_that_waits_for_an_answer),
        ("one model server serves until the settings change", one_model_server_serves_until_the_settings_change),
        ("a new model waits for the end of the run", a_new_model_waits_for_the_end_of_the_run),
        ("a page that is loaded again gets the open question", a_page_that_is_loaded_again_gets_the_open_question),
        ("a failed start leaves the chat usable", a_failed_start_leaves_the_chat_usable),
        ("a note is forgotten and taken back", a_note_is_forgotten_and_taken_back),
        ("strange values from the interface are refused", strange_values_from_the_interface_are_refused),
    ];
    for (i, (name, test)) in tests.into_iter().enumerate() {
        let dir = dir.join(i.to_string());
        std::fs::create_dir_all(dir.join("project")).unwrap();
        test(&dir);
        println!("test {name} ... ok");
    }
}

// ---- Help ----

struct App {
    core: Arc<Core>,
    events: Receiver<Value>,
    project: PathBuf,
}

impl App {
    fn new(dir: &Path, model: Option<Model>) -> Self {
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let core = Core::new(&dir.join("data"), Box::new(move |e| drop(tx.lock().unwrap().send(e))));
        core.save_settings(Settings { model, server: std::env::current_exe().ok(), ..Settings::default() }).unwrap();
        Self { core: Arc::new(core), events, project: dir.join("project") }
    }

    fn send(&self, chat: Option<&str>, text: &str) -> String {
        self.core.send(&self.project, chat.map(str::to_owned), text.into()).unwrap()
    }

    /// Events up to the first one of this type.
    fn until(&self, kind: &str) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let e = self.events.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| panic!("no {kind} after {seen:#?}"));
            let last = e["type"] == kind;
            assert!(last || !["done", "error", "stopped"].contains(&e["type"].as_str().unwrap()), "{e} instead of {kind}");
            seen.push(e);
            if last {
                return seen;
            }
        }
    }
}

fn says(text: &str) -> Value {
    json!({"choices": [{"finish_reason": "stop", "message": {"content": text}}], "usage": {"prompt_tokens": 50, "completion_tokens": 5}})
}

fn runs(command: &str) -> Value {
    json!({"choices": [{"finish_reason": "tool_calls", "message": {"content": "", "tool_calls": [{"id": "c", "type": "function",
        "function": {"name": "run_command", "arguments": json!({"command": command}).to_string()}}]}}],
        "usage": {"prompt_tokens": 50, "completion_tokens": 5}})
}

struct Request {
    line: String,
    key: String,
    body: Value,
}

fn read(s: &TcpStream) -> Option<Request> {
    let mut r = BufReader::new(s);
    let (mut line, mut key, mut len) = (String::new(), String::new(), 0);
    r.read_line(&mut line).ok()?;
    loop {
        let mut header = String::new();
        if r.read_line(&mut header).ok()? <= 2 {
            break;
        }
        let (name, value) = header.split_once(':')?;
        match name.to_lowercase().as_str() {
            "content-length" => len = value.trim().parse().ok()?,
            "authorization" => key = value.trim().trim_start_matches("Bearer ").to_owned(),
            _ => {}
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Request { line, key, body: serde_json::from_slice(&body).unwrap_or_default() })
}

fn reply(mut s: &TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let _ = write!(s, "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
}

/// A server that already runs and gives these answers in turn.
fn scripted(replies: Vec<Value>) -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || for body in replies {
        let (s, _) = listener.accept().unwrap();
        read(&s).unwrap();
        reply(&s, 200, &body);
    });
    Model::Url { url, name: "scripted".into() }
}

/// Behaves like llama-server and leaves its port next to the model.
fn stand_in(args: &[std::ffi::OsString]) {
    let after = |flag: &str| args.iter().skip_while(|a| *a != flag).nth(1).unwrap().to_str().unwrap().to_owned();
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        std::process::exit(0);
    });
    let (port, key) = (after("--port"), std::env::var("LLAMA_API_KEY").unwrap());
    if after("-m").ends_with("slow.gguf") {
        std::thread::sleep(Duration::from_secs(60));
    }
    let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let ports = Path::new(&after("-m")).with_file_name("ports");
    let mut ports = std::fs::OpenOptions::new().create(true).append(true).open(ports).unwrap();
    writeln!(ports, "{port}").unwrap();
    for s in listener.incoming().flatten() {
        let Some(r) = read(&s) else { continue };
        if r.line.starts_with("GET /health") {
            reply(&s, 200, &json!({}));
        } else if r.key != key {
            reply(&s, 401, &json!({}));
        } else if r.body["messages"].is_null() {
            reply(&s, 400, &json!({}));
        } else if r.body.to_string().contains("Ask me something") && !r.body.to_string().contains("tool_call_id") {
            reply(&s, 200, &runs("echo x > yes.txt"));
        } else {
            reply(&s, 200, &says(&format!("{} messages at {port}", r.body["messages"].as_array().unwrap().len())));
        }
    }
}

/// A model file with one empty layer, enough for the planner.
fn tiny_model(path: PathBuf) -> PathBuf {
    let text = |t: &str| [&(t.len() as u64).to_le_bytes(), t.as_bytes()].concat();
    let mut b = [&b"GGUF"[..], &3u32.to_le_bytes(), &1u64.to_le_bytes(), &3u64.to_le_bytes()].concat();
    b.extend([text("general.architecture"), 8u32.to_le_bytes().into(), text("toy")].concat());
    for key in ["toy.block_count", "toy.attention.head_count"] {
        b.extend([text(key), 4u32.to_le_bytes().into(), 1u32.to_le_bytes().into()].concat());
    }
    b.extend([text("blk.0.x"), 1u32.to_le_bytes().into(), 8u64.to_le_bytes().into(), vec![0; 12]].concat());
    b.resize(b.len().next_multiple_of(32) + 32, 0);
    std::fs::write(&path, b).unwrap();
    path
}

fn is_up(port: &str) -> bool {
    // Windows takes 2 s to report a dead one.
    let address = format!("127.0.0.1:{port}").parse().unwrap();
    TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

fn goes_down(port: &str) -> bool {
    let start = Instant::now();
    while is_up(port) {
        if start.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

// ---- Tests ----

fn a_command_runs_after_a_yes_and_not_after_a_no(dir: &Path) {
    let make = |name: &str| runs(&format!("echo x > {name}"));
    let app = App::new(dir, Some(scripted(vec![make("yes.txt"), make("no.txt"), says("All done."), says("Again.")])));
    let chat = app.send(None, "Make two files");
    for allow in [true, false] {
        let seen = app.until("ask");
        let ask = seen.last().unwrap();
        assert!(seen.iter().all(|e| e["chat"] == *chat), "{seen:#?}");
        assert_eq!((&ask["kind"], &ask["path"]), (&json!("command"), &Value::Null));
        // Nothing else may start or restart the app in the meantime.
        let busy = app.core.send(&app.project, None, "hello".into()).unwrap_err().to_string();
        assert!(busy.contains("still working") && !app.core.close_if_idle());
        app.core.answer(ask["ask"].as_u64().unwrap() + 1, true);
        app.core.answer(ask["ask"].as_u64().unwrap(), allow);
        assert_eq!(app.until("answered").last().unwrap()["allow"], json!(allow));
    }
    let seen = app.until("done");
    let states: Vec<&Value> = seen.iter().filter(|e| e["item"]["type"] == "tool").map(|e| &e["item"]["state"]).collect();
    assert_eq!(states.last(), Some(&&json!("declined")));
    assert_eq!(seen[seen.len() - 2], json!({"type": "status", "state": "idle", "chat": chat}));
    assert_eq!(seen.last().unwrap()["totals"]["steps"], 3);
    assert_eq!(["yes.txt", "no.txt"].map(|f| app.project.join(f).exists()), [true, false]);

    // The chat can go on right away, and is found again later.
    assert_eq!(app.send(Some(&chat), "And now?"), chat);
    app.until("done");
    let list = app.core.chats(&app.project).unwrap();
    assert_eq!((list.len(), list[0].id.as_str(), list[0].title.as_str()), (1, chat.as_str(), "Make two files"));
    let shown = serde_json::to_value(app.core.chat(&app.project, &chat).unwrap()).unwrap();
    let kinds: Vec<&str> = shown["items"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["user", "tool", "tool", "text", "user", "text"]);
}

fn a_stop_ends_a_run_that_waits_for_an_answer(dir: &Path) {
    let app = App::new(dir, Some(scripted(vec![runs("echo x > no.txt"), runs("echo x > no.txt")])));
    let chat = app.send(None, "Go");
    app.until("ask");
    app.core.stop("another-chat");
    app.core.stop(&chat);
    app.until("stopped");
    // Closing the app does the same.
    app.send(Some(&chat), "Go on");
    app.until("ask");
    app.core.close();
    app.until("stopped");
    assert!(app.core.send(&app.project, None, "Too late".into()).is_err());
    assert!(!app.project.join("no.txt").exists());
}

fn one_model_server_serves_until_the_settings_change(dir: &Path) {
    let file = tiny_model(dir.join("m.gguf"));
    let ports = || -> Vec<String> { std::fs::read_to_string(dir.join("ports")).unwrap().lines().map(str::to_owned).collect() };
    let app = App::new(dir, Some(Model::File { file }));
    let chat = app.send(None, "One");
    let seen = app.until("done");
    assert!(seen.iter().any(|e| e["state"] == "loading_model" && e["seconds"].is_u64()), "{seen:#?}");
    app.send(Some(&chat), "Two");
    let answer = app.until("done").iter().rev().find(|e| e["item"]["type"] == "text").unwrap()["item"]["text"].clone();
    // System, One, its answer and Two, from the server that was already there.
    assert_eq!((answer, ports().len()), (json!(format!("4 messages at {}", ports()[0])), 1));

    // Other settings do not touch it. A new window size needs a new server.
    let save = |change: fn(&mut Settings)| {
        let mut s = app.core.settings();
        change(&mut s);
        app.core.save_settings(s).unwrap();
    };
    save(|s| s.theme = Theme::Dark);
    assert!(is_up(&ports()[0]));
    save(|s| s.ctx = 8192);
    assert!(goes_down(&ports()[0]));
    app.send(Some(&chat), "Three");
    app.until("done");
    assert_eq!(ports().len(), 2);

    // A server that died is replaced.
    assert!(app.core.close_if_idle() && goes_down(&ports()[1]));
    app.core.reopen();
    app.send(Some(&chat), "Four");
    app.until("done");
    assert_eq!(ports().len(), 3);
    app.core.close();
    assert!(goes_down(&ports()[2]), "a model server is left running");
}

fn a_new_model_waits_for_the_end_of_the_run(dir: &Path) {
    let ports = || -> Vec<String> { std::fs::read_to_string(dir.join("ports")).unwrap().lines().map(str::to_owned).collect() };
    let app = App::new(dir, Some(Model::File { file: tiny_model(dir.join("m.gguf")) }));
    let chat = app.send(None, "Ask me something");
    let ask = app.until("ask").pop().unwrap();
    // The interface offers this for the next request while this one still runs.
    let other = Some(Model::File { file: tiny_model(dir.join("other.gguf")) });
    app.core.save_settings(Settings { model: other, ..app.core.settings() }).unwrap();
    assert!(is_up(&ports()[0]), "the model server of the run was stopped");
    app.core.answer(ask["ask"].as_u64().unwrap(), true);
    app.until("done");
    assert!(app.project.join("yes.txt").exists() && goes_down(&ports()[0]));
    app.send(Some(&chat), "Hello");
    app.until("done");
    assert_eq!(ports().len(), 2);
    app.core.close();
}

fn a_page_that_is_loaded_again_gets_the_open_question(dir: &Path) {
    let app = App::new(dir, Some(scripted(vec![runs("echo x > yes.txt"), says("Done.")])));
    app.core.tell_again();
    let chat = app.send(None, "Make a file\nplease");
    let ask = app.until("ask").pop().unwrap();
    app.core.tell_again();
    let mut seen = app.until("ask");
    let again = seen.pop().unwrap();
    assert_eq!((&again["ask"], &again["text"], &again["chat"]), (&ask["ask"], &ask["text"], &json!(chat)));
    assert_eq!(again["project"], json!(app.project));
    assert_eq!((seen.len(), &seen[0]["state"]), (1, &json!("waiting")), "{seen:#?}");
    app.core.answer(ask["ask"].as_u64().unwrap(), true);
    app.until("answered");
    app.core.tell_again();
    // An answered question does not come back, and after the run there is nothing to tell.
    assert!(app.until("done").iter().all(|e| e["type"] != "ask"));
    app.core.tell_again();
    assert!(app.events.recv_timeout(Duration::from_millis(200)).is_err());

    // A new chat can be opened while its model is loading. The ledger does not know it yet.
    let file = tiny_model(dir.join("slow.gguf"));
    app.core.save_settings(Settings { model: Some(Model::File { file }), ..app.core.settings() }).unwrap();
    let chat = app.send(None, "Load it\nplease");
    app.until("status");
    let shown = app.core.chat(&app.project, &chat).unwrap();
    assert_eq!((shown.title.as_str(), shown.items.len()), ("Load it", 0));
    assert!(app.core.chat(&app.project, "1-2").is_err());
    app.core.stop(&chat);
    app.until("stopped");
    assert!(app.core.chat(&app.project, &chat).is_err());
}

fn a_failed_start_leaves_the_chat_usable(dir: &Path) {
    let app = App::new(dir, None);
    assert!(app.core.send(&app.project, None, "Hello".into()).unwrap_err().to_string().contains("choose a model"));
    // This server ends at once.
    let mut settings = app.core.settings();
    settings.model = Some(Model::File { file: tiny_model(dir.join("m.gguf")) });
    settings.server = localforge::server::on_path(if cfg!(windows) { "hostname" } else { "true" });
    app.core.save_settings(settings.clone()).unwrap();
    let chat = app.send(None, "Hello");
    let error = app.until("error").pop().unwrap();
    let text = error["text"].as_str().unwrap();
    assert!(text.starts_with("Llama-server stopped early") && text.ends_with('.') && !text.contains('\n'), "{error}");
    settings.server = std::env::current_exe().ok();
    app.core.save_settings(settings).unwrap();
    assert_eq!(app.send(Some(&chat), "Hello"), chat);
    app.until("done");
    app.core.close();
}

fn a_note_is_forgotten_and_taken_back(dir: &Path) {
    let app = App::new(dir, None);
    let (core, project, other) = (&app.core, &app.project, &dir.join("other"));
    std::fs::create_dir(other).unwrap();
    let id = core.add_note(project, AtomKind::Trap, "The port is 5433").unwrap().id;
    core.add_note(other, AtomKind::Trap, "The port is 5433").unwrap();
    let texts = |project: &Path| core.notes(project, None).unwrap().into_iter().map(|n| n.content).collect::<Vec<_>>();
    // Another folder has its own notes, so it cannot reach this one.
    let sentence = |e: anyhow::Error| localforge_desktop::sentence(&e);
    assert_eq!(sentence(core.forget_note(other, &id).unwrap_err()), "Not found: this note is not one of this project.");
    assert!(core.forget_note(&dir.join("gone"), &id).is_err() && core.forget_note(project, "").is_err());
    core.forget_note(project, &id).unwrap();
    assert!(texts(project).is_empty() && texts(other) == ["The port is 5433"]);
    assert!(core.restore_note(other, &id).is_err());
    let back = core.restore_note(project, &id).unwrap();
    assert_eq!((back.id, back.trust, back.stale), (id.clone(), "you", false));
    // The user writes the same note again before taking the first one back.
    core.forget_note(project, &id).unwrap();
    let again = core.add_note(project, AtomKind::Trap, "The port is 5433").unwrap().id;
    assert_eq!(core.restore_note(project, &id).unwrap().id, again);
    assert_eq!(texts(project), ["The port is 5433"]);
}

fn strange_values_from_the_interface_are_refused(dir: &Path) {
    let app = App::new(dir, Some(scripted(vec![])));
    let (core, project) = (&app.core, &app.project);
    let send = |project: &Path, chat: Option<&str>, text: &str| core.send(project, chat.map(str::to_owned), text.into());
    std::fs::write(project.join("file"), "x").unwrap();
    for bad in [Path::new(""), Path::new("."), &project.join("file"), &project.join("gone")] {
        assert!(send(bad, None, "Hi").is_err() && core.chats(bad).is_err() && core.notes(bad, None).is_err(), "{bad:?}");
    }
    for bad in ["", "../x", "a b", "a'--", &"1".repeat(65)] {
        assert!(send(project, Some(bad), "Hi").is_err() && core.chat(project, bad).is_err(), "{bad}");
    }
    assert!(send(project, None, " \n").is_err() && send(project, None, &"x".repeat(200_001)).is_err());
    assert!(core.chat(project, "1-2").unwrap_err().to_string().contains("not found"));
    assert!(core.plan(&project.join("file"), 8192).is_err());
    assert_eq!(core.plan(&tiny_model(dir.join("m.gguf")), 0).unwrap().layers, 1);

    assert!(core.add_note(project, AtomKind::Rule, "  ").is_err());
    assert!(core.add_note(project, AtomKind::Rule, &"many words ".repeat(300)).unwrap_err().to_string().contains("Split"));
    let added = core.add_note(project, AtomKind::Rule, " Never push to main ").unwrap();
    let found = core.notes(project, Some("push")).unwrap();
    assert_eq!((found.len(), &found[0].id, found[0].content.as_str(), found[0].trust), (1, &added.id, "Never push to main", "you"));
}
