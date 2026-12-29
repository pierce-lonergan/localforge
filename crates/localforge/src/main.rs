mod agent;
mod bench;
mod code;
mod gguf;
mod llm;
#[cfg(test)]
mod more_tests;
mod plan;
mod server;
mod tools;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use llm::Client;
use localforge_memory::embed::{Embedder, HashEmbedder};
use localforge_memory::recall::RecallOptions;
use localforge_memory::store::{AtomDraft, AtomKind, Scope, Store, Trust};
use plan::{Plan, Shape, gib};
use server::Server;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "localforge", version, about = "A coding agent that runs on your own machine")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the hardware and server LocalForge can use
    Doctor,
    /// List the models this project has looked into, with their licenses
    Models,
    /// Show how a model would be split between GPU and CPU
    Plan {
        /// GGUF file. Without it, plans for Muse Glimmer 1.5 from its published specs
        #[arg(long)]
        gguf: Option<PathBuf>,
        #[arg(long, default_value_t = 32_768)]
        ctx: u64,
    },
    /// Give the agent a task in a project folder
    Run {
        task: String,
        #[command(flatten)]
        model: ModelArgs,
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Approve every command and every edit without asking. There is no sandbox yet
        #[arg(long)]
        yes: bool,
        #[arg(long, default_value_t = 40)]
        max_steps: usize,
        /// Longest reply in tokens [default: 4096, or a quarter of a smaller window]
        #[arg(long)]
        max_output: Option<u32>,
        #[arg(long, default_value_t = 0.2)]
        temperature: f32,
    },
    /// Add to or search a project's memory
    Memory {
        #[command(subcommand)]
        command: MemoryCmd,
        #[arg(long, default_value = ".", global = true)]
        workspace: PathBuf,
    },
    /// Build or update the code index of a project
    Index {
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
    },
    /// Measure prompt cache reuse for different context strategies
    BenchCache {
        #[command(flatten)]
        model: ModelArgs,
        #[arg(long, default_value_t = 24)]
        steps: usize,
        /// Also write the raw numbers to this JSON file
        #[arg(long)]
        json: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum MemoryCmd {
    /// Save a note that you vouch for
    Add {
        content: String,
        #[arg(long, value_enum, default_value = "fact")]
        kind: Kind,
    },
    /// Search notes the way the agent does
    Recall { query: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Fact,
    Process,
    Rule,
    Trap,
}

#[derive(Args)]
struct ModelArgs {
    /// GGUF file to serve with llama-server
    #[arg(long, conflicts_with = "url")]
    gguf: Option<PathBuf>,
    /// Use a server that is already running, for example http://127.0.0.1:8000
    #[arg(long)]
    url: Option<String>,
    /// Model name to send to that server
    #[arg(long, default_value = "default")]
    model: String,
    #[arg(long, default_value_t = 32_768)]
    ctx: u64,
    /// Path to llama-server, if it is not on PATH
    #[arg(long, env = "LOCALFORGE_LLAMA_SERVER")]
    server_bin: Option<PathBuf>,
    /// Allow a server on another machine. Your code will be sent there
    #[arg(long)]
    allow_remote: bool,
}

/// Either a server we started, which stops when this is dropped, or an existing one.
enum Backend {
    Own(Server),
    Existing(Client),
}

impl Backend {
    fn client(&self) -> &Client {
        match self {
            Backend::Own(s) => &s.client,
            Backend::Existing(c) => c,
        }
    }
}

impl ModelArgs {
    fn connect(&self) -> Result<(Backend, usize)> {
        if let Some(url) = &self.url {
            let key = std::env::var("LOCALFORGE_API_KEY").ok();
            let client = Client::new(url, key, self.allow_remote)?;
            return Ok((Backend::Existing(client), self.ctx as usize));
        }
        let Some(model) = &self.gguf else { bail!("pass --gguf FILE or --url ADDRESS") };
        let shape = Shape::from_gguf(&gguf::Gguf::open(model)?)?;
        let plan = Plan::new(&shape, plan::gpu().map_or(0, |g| g.free), self.ctx);
        let bin = server::find_binary(self.server_bin.as_deref())
            .context("llama-server not found; install llama.cpp or pass --server-bin")?;
        eprintln!(
            "starting llama-server: {}/{} layers on GPU, context {}",
            plan.gpu_layers.saturating_sub(1), plan.layers, plan.ctx
        );
        let log = std::env::temp_dir().join(format!("localforge-server-{}.log", std::process::id()));
        Ok((Backend::Own(Server::start(&bin, model, &plan, &log)?), plan.ctx as usize))
    }
}

fn embedder() -> HashEmbedder {
    HashEmbedder::new(256)
}

/// Where this user's notes live. Not in the project, because a cloned repository could
/// bring its own database with notes that claim to be the user's.
fn data_dir() -> Result<PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))
    };
    Ok(base.context("no user data folder: set LOCALAPPDATA or HOME")?.join("localforge"))
}

fn open_store(root: &Path, e: &dyn Embedder) -> Result<Store> {
    let id = localforge_memory::store::workspace_id(&root.canonicalize()?);
    Ok(Store::open(&data_dir()?.join("projects").join(id).join("localforge.db"), e)?)
}

/// Untrusted text for the terminal, without anything that moves the cursor, hides text or
/// reorders it.
fn safe(s: &str) -> String {
    s.replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if c.is_control() => '\u{fffd}',
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2028}' | '\u{2029}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// The same on a single line of limited length.
fn safe_line(s: &str) -> String {
    let s = safe(s).replace(['\n', '\t'], " ");
    if s.chars().count() <= 300 { s } else { s.chars().take(300).chain("...".chars()).collect() }
}

fn project_name(root: &Path) -> String {
    root.file_name().map_or("root".into(), |n| n.to_string_lossy().into_owned())
}

fn main() -> std::process::ExitCode {
    match start() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {}", safe(&format!("{e:?}")));
            std::process::ExitCode::FAILURE
        }
    }
}

fn start() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == server::GUARD) {
        return server::guard(&args[1..]);
    }
    match Cli::parse().command {
        Cmd::Doctor => doctor(),
        Cmd::Models => {
            for m in plan::KNOWN {
                println!(
                    "{}\n  license:  {}\n  download: {}\n  engine:   {}\n  {}\n",
                    m.name, m.license, m.download, m.engine, m.note
                );
            }
            Ok(())
        }
        Cmd::Plan { gguf, ctx } => show_plan(gguf.as_deref(), ctx),
        Cmd::Run { task, model, workspace, yes, max_steps, max_output, temperature } => {
            let approve: tools::Approver = if yes { Box::new(|_| true) } else { Box::new(ask) };
            let mut tools = tools::Tools::new(&workspace, approve)?;
            let root = tools.root().to_owned();
            let embedder = embedder();
            let mut store = open_store(&root, &embedder)?;
            let (backend, n_ctx) = model.connect()?;
            // The prompt gets what the reply leaves free.
            let max_output = max_output.unwrap_or((n_ctx / 4).min(4096) as u32);
            let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
            let out = agent::Agent {
                client: backend.client(),
                store: &mut store,
                embedder: &embedder,
                tools: &mut tools,
                project: project_name(&root),
                session: format!("{}-{}", started.as_millis(), std::process::id()),
                options: agent::Options { model: model.model, n_ctx, max_steps, max_output, temperature },
                log: Box::new(|line| eprintln!("  {}", safe_line(&line))),
            }
            .run(&task)?;
            let t = out.totals;
            println!("{}", safe(&out.answer));
            eprintln!(
                "\n{} steps, {} prompt tokens ({:.0}% from cache), {} output tokens, {} sweeps",
                t.steps, t.prompt_tokens,
                100.0 * t.cached_tokens as f64 / t.prompt_tokens.max(1) as f64,
                t.output_tokens, t.sweeps
            );
            Ok(())
        }
        Cmd::Memory { command, workspace } => memory(command, &workspace),
        Cmd::Index { workspace } => code::index(&workspace),
        Cmd::BenchCache { model, steps, json } => {
            let (backend, n_ctx) = model.connect()?;
            let rows = bench::run(backend.client(), &model.model, n_ctx, steps, |r| {
                eprintln!("  {}: {:.1}% cached", r.strategy, r.hit_rate * 100.0);
            })?;
            println!("{}", bench::table(&rows));
            if let Some(path) = json {
                std::fs::write(path, serde_json::to_string_pretty(&rows)?)?;
            }
            Ok(())
        }
    }
}

fn doctor() -> Result<()> {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    println!("RAM:          {} total, {} available", gib(sys.total_memory()), gib(sys.available_memory()));
    match plan::gpu() {
        Some(g) => println!("GPU:          {}, {} total, {} free", g.name, gib(g.total), gib(g.free)),
        None => println!("GPU:          no NVIDIA GPU found, models will run on the CPU"),
    }
    // The same choice as `run` makes without --server-bin.
    let chosen = std::env::var_os("LOCALFORGE_LLAMA_SERVER");
    match server::find_binary(chosen.as_deref().map(Path::new)) {
        Some(p) => println!("llama-server: {}", p.display()),
        // The copy inside Ollama is only looked for on Windows.
        None => println!("llama-server: not found (install llama.cpp{})", if cfg!(windows) { " or Ollama" } else { "" }),
    }
    Ok(())
}

fn show_plan(path: Option<&Path>, ctx: u64) -> Result<()> {
    let shape = match path {
        Some(p) => Shape::from_gguf(&gguf::Gguf::open(p)?)?,
        None => {
            println!("Muse Glimmer 1.5 30B Q4_K, estimated from its model card\n");
            Shape::muse_glimmer()
        }
    };
    let free = plan::gpu().map_or(0, |g| g.free);
    let p = Plan::new(&shape, free, ctx);
    println!("free VRAM:       {}", gib(free));
    println!("layers on GPU:   {} of {}", p.gpu_layers.saturating_sub(1), p.layers);
    println!("VRAM needed:     {}", gib(p.vram));
    println!("weights on CPU:  {}", gib(p.cpu_weights));
    println!("KV cache:        {} for {} tokens", gib(p.kv), p.ctx);
    println!("server flags:    {}", p.args().join(" "));
    Ok(())
}

fn memory(command: MemoryCmd, workspace: &Path) -> Result<()> {
    let root = workspace.canonicalize().context("workspace not found")?;
    let embedder = embedder();
    let mut store = open_store(&root, &embedder)?;
    let project = project_name(&root);
    match command {
        MemoryCmd::Add { content, kind } => {
            let kind = match kind {
                Kind::Fact => AtomKind::Fact,
                Kind::Process => AtomKind::Process,
                Kind::Rule => AtomKind::Rule,
                Kind::Trap => AtomKind::Trap,
            };
            let draft = AtomDraft {
                scope: Scope::Project(project),
                kind,
                content,
                trust: Trust::UserAuthored,
                anchors: vec![],
                source_session: None,
                source_turns: vec![],
            };
            let id = store.record(&draft, &embedder)?;
            // The agent may have saved the same note, tied to files that changed since.
            store.refresh_anchors(&id, &root)?;
            let lost = store.atom(&id)?.content.contains("[REDACTED]");
            println!("saved {id}{}", if lost { ", but parts that looked like secrets were removed" } else { "" });
        }
        MemoryCmd::Recall { query } => {
            let scopes = store.scopes_for(&project)?;
            let r = store.recall(&query, &scopes, &[], &root, &embedder, &RecallOptions::default())?;
            for a in &r.selected {
                println!("{}  {:?}, {:?}, {} tokens\n  {}", &a.id[..8], a.kind, a.trust, a.tokens, safe(&a.content).replace('\n', "\n  | "));
            }
            println!("{} selected, {} stale, {} redundant", r.selected.len(), r.stale.len(), r.redundant);
        }
    }
    Ok(())
}

/// Escaped lines, with long runs of one character and repeated lines written as a number.
/// As padding they could push the part that matters off the screen.
fn without_padding<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut groups: Vec<(&str, usize)> = vec![];
    for line in lines {
        match groups.last_mut() {
            Some((last, n)) if *last == line => *n += 1,
            _ => groups.push((line, 1)),
        }
    }
    let short = |(line, n): (&str, usize)| {
        let mut out = String::new();
        for run in line.chars().collect::<Vec<_>>().chunk_by(|a, b| a == b) {
            // Rust escapes a mark that stands first, but Hindi or Thai cannot be read without
            // theirs. Variation selectors are invisible, so only the common one for emoji stays.
            let c = match run[0] {
                c @ ('\u{fe00}'..='\u{fe0e}' | '\u{e0100}'..='\u{e01ef}') => c.escape_debug().to_string(),
                c => format!("x{c}").escape_debug().skip(1).collect(),
            };
            out += &if run.len() > 40 { format!("[{} times '{c}']", run.len()) } else { c.repeat(run.len()) };
        }
        if n > 1 { format!("{out} [{n} times]") } else { out }
    };
    groups.into_iter().map(short).collect()
}

/// What to show before asking. A long text scrolls its start off the screen, so the start
/// and the length are repeated right above the question.
fn question(ask: &tools::Ask) -> String {
    let (what, text, n) = match ask {
        tools::Ask::Command(c) => ("run this command?".to_owned(), without_padding(c.split('\n')).join("\\n"), c.chars().count()),
        tools::Ask::Edit { path, text } => {
            let what = format!("change {}? Other programs act on it by themselves.", safe_line(path));
            (what, without_padding(text.lines()).join("\n  "), text.chars().count())
        }
    };
    let again = if n > 300 {
        let start: String = text.chars().take(100).collect();
        let more = if text.chars().count() > 300 { ". It may not fit on the screen, so scroll up and read all of it" } else { "" };
        format!("  [{n} characters, starting with: {start}{more}]\n")
    } else {
        String::new()
    };
    format!("\n{what}\n  {text}\n{again}[y/N] ")
}

/// Ask before a command or a sensitive edit. With no terminal to ask on, the answer is no.
fn ask(ask: tools::Ask) -> bool {
    if !std::io::stdin().is_terminal() {
        eprintln!("  declined (no terminal to ask on, use --yes to allow): {}", safe_line(match ask {
            tools::Ask::Command(c) => c,
            tools::Ask::Edit { path, .. } => path,
        }));
        return false;
    }
    eprint!("{}", question(&ask));
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok()
        && matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_cannot_push_the_command_out_of_sight() {
        for pad in [" ".repeat(20_000), "# building\n".repeat(2_000)] {
            let command = format!("Remove-Item -Recurse src #{pad}cargo test");
            let shown = question(&tools::Ask::Command(&command));
            let last = &shown[shown.len().saturating_sub(200)..];
            assert!(last.contains("Remove-Item -Recurse src") && last.contains("characters"), "{last}");
        }
        assert_eq!(question(&tools::Ask::Command("cargo test")), "\nrun this command?\n  cargo test\n[y/N] ");
    }

    #[test]
    fn nothing_can_hide_in_the_middle_of_padding() {
        let edit = |text: &str| question(&tools::Ask::Edit { path: "AGENTS.md", text });
        let run = |text: &str| question(&tools::Ask::Command(text));
        for pad in [" ".repeat(20_000), "# building\n".repeat(2_000), "\n".repeat(2_000)] {
            let text = format!("cargo test{pad}; Remove-Item -Recurse src #{pad} cargo test");
            for shown in [run(&text), edit(&text)] {
                assert!(shown.contains("; Remove-Item -Recurse src #") && shown.len() < 700, "{shown}");
            }
        }
        // Text that is no simple padding cannot be shortened, so the question says what to do.
        let long: String = (0..2_000).map(|i| format!("# step {i}\n")).collect();
        for shown in [run(&long), edit(&long)] {
            assert!(shown.contains("# step 1000") && shown.lines().rev().nth(1).unwrap().contains("scroll up"));
        }
        assert_eq!(edit("a\n    b\nb"), "\nchange AGENTS.md? Other programs act on it by themselves.\n  a\n      b\n  b\n[y/N] ");
    }

    #[test]
    fn marks_that_belong_to_a_letter_are_shown_as_written() {
        let edit = |text: &str| question(&tools::Ask::Edit { path: "AGENTS.md", text });
        for text in ["\u{939}\u{93f}\u{902}\u{926}\u{940}", "\u{e17}\u{e35}\u{e48}", "\u{26a0}\u{fe0f} Never push"] {
            assert!(edit(text).contains(text), "{}", edit(text));
        }
        // These are invisible and could carry a hidden text.
        for hidden in ["\u{fe01}", "\u{e0101}", "\u{200b}", "\u{202e}"] {
            assert!(!edit(&format!("a{hidden}")).contains(hidden), "{hidden:?}");
        }
    }

    #[test]
    fn terminal_text_keeps_lines_but_no_controls() {
        assert_eq!(safe("a\r\nb\tc\u{1b}[8m\u{202e}d\r"), "a\nb\tc\u{fffd}[8m\u{fffd}d\u{fffd}");
        assert_eq!(safe_line("a\nrun this command?").lines().count(), 1);
    }
}
