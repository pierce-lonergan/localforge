//! File and shell tools. File access is confined to the workspace. Commands are not
//! sandboxed yet, so each one needs approval unless the user opts out.

use crate::process;
use crate::stop::Stop;
use anyhow::{Context, Result, bail, ensure};
use localforge_memory::estimate_tokens;
use localforge_memory::prefix::ToolSpec;
use localforge_memory::scrub::scrub;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_FILE: u64 = 2 << 20;
const MAX_OUTPUT: usize = 12_000;
const MAX_LINES: usize = 300;
const MAX_FILES: usize = 300;
const MAX_HITS: usize = 60;
/// Bytes kept from each end of a command's output.
const KEEP: usize = 64 << 10;
const SKIP_DIRS: &[&str] = &[".git", ".localforge", "target", "node_modules", ".venv", "dist"];

/// Send text as UTF-8.
const PS_BEFORE: &str = "try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}";
/// Pass on the program's own exit code. With `2>&1`, PowerShell 5.1 calls any text on
/// stderr a failure, even when the program exits with 0.
const PS_AFTER: &str = "$ok = $?; $c = $LASTEXITCODE; if (-not $ok) { if ($c) { exit $c }; \
    if ($c -eq 0 -and \"$($Error[0].FullyQualifiedErrorId)\" -like 'NativeCommandError*') { exit 0 }; exit 1 }";

/// Something the user has to allow first.
pub enum Ask<'a> {
    Command(&'a str),
    /// An edit to a file that other programs run or trust without asking.
    Edit { path: &'a str, text: &'a str },
}

pub type Approver = Box<dyn FnMut(Ask) -> bool>;

/// Editors, git hooks, cargo and later LocalForge sessions act on these by themselves.
const ACTIVE_DIRS: &[&str] = &[".vscode", ".idea", ".husky", ".githooks", ".cargo", ".github", ".devcontainer"];
const ACTIVE_FILES: &[&str] = &["AGENTS.md", ".envrc", "build.rs"];

fn acts_by_itself(rel: &str) -> bool {
    let rel = rel.replace('\\', "/").to_lowercase();
    let name = rel.rsplit('/').next().unwrap_or_default();
    ACTIVE_FILES.iter().any(|f| f.eq_ignore_ascii_case(name)) || rel.split('/').any(|c| ACTIVE_DIRS.contains(&c))
}

/// Names Windows keeps for devices. Git and many programs cannot open such a file.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim().to_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                n.chars().count() == 1 && n.chars().all(|c| "123456789\u{b9}\u{b2}\u{b3}".contains(c))
            })
        })
}

pub struct Tools {
    root: PathBuf,
    /// Where commands start: the same folder as the user named it.
    start: PathBuf,
    approve: Approver,
    pub command_timeout: Duration,
    /// Ends a command and refuses changes once it is set.
    pub stop: Stop,
}

pub fn specs() -> Vec<ToolSpec> {
    let text = |d: &str| json!({"type": "string", "description": d});
    let int = |d: &str| json!({"type": "integer", "description": d});
    let spec = |id, name: &str, description: &str, properties: Value, required: &[&str]| ToolSpec {
        id,
        name: name.into(),
        description: description.into(),
        parameters: json!({"type": "object", "properties": properties, "required": required}),
    };
    vec![
        spec(1, "read_file", "Read lines from a text file in the workspace.",
            json!({"path": text("Relative path"), "start": int("First line, from 1"), "end": int("Last line")}), &["path"]),
        spec(2, "list_files", "List files under a folder.",
            json!({"path": text("Relative folder, default is the workspace root")}), &[]),
        spec(3, "search", "Find text in files, ignoring case. Returns path:line: text.",
            json!({"text": text("Text to find"), "path": text("Relative folder to search")}), &["text"]),
        spec(4, "edit_file", "Replace one block of text in a file. Copy the old text exactly and include enough lines to be unique. To create a file, leave search empty.",
            json!({"path": text("Relative path"), "search": text("Existing text to replace"), "replace": text("New text")}), &["path", "search", "replace"]),
        spec(5, "run_command", if cfg!(windows) {
            "Run a command in the workspace, such as a build or test. The shell is Windows PowerShell 5.1: separate commands with ; because && does not work."
        } else {
            "Run a command in the workspace with sh, such as a build or test."
        },
            json!({"command": text("Command line")}), &["command"]),
        spec(6, "memory_recall", "Search notes saved in earlier sessions.",
            json!({"query": text("What you want to know")}), &["query"]),
        spec(7, "memory_save", "Save something useful for later sessions: a fact, a process that worked, or a trap to avoid.",
            json!({"content": text("One self-contained note"),
                "kind": {"type": "string", "enum": ["fact", "process", "trap"]},
                "files": {"type": "array", "items": {"type": "string"}, "description": "Files this note depends on"}}), &["content", "kind"]),
        spec(8, "restore_turn", "Get back the exact text of output that was folded.",
            json!({"turn": int("Turn number from the folded marker")}), &["turn"]),
        spec(9, "code_query", "Look up code in an index instead of reading whole files: where a symbol is defined, who calls it, what it calls, or the outline of a file.",
            json!({"kind": {"type": "string", "enum": ["symbol", "callers", "callees", "outline"]},
                "name": text("Symbol such as open or Store::open. For outline, a file path")}), &["kind", "name"]),
    ]
}

/// The argument that says what a call acted on.
pub fn target(tool: &str, args: &Value) -> Option<String> {
    let key = match tool {
        "run_command" => "command",
        "search" => "text",
        "memory_recall" => "query",
        "memory_save" => "content",
        "code_query" => "name",
        _ => "path",
    };
    // Scrub first: a secret cut in half no longer looks like one.
    let s = scrub(args[key].as_str()?).0;
    let n = s.chars().count();
    Some(if n <= 120 { s } else { format!("{}... [{n} characters]", s.chars().take(120).collect::<String>()) })
}

pub fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().with_context(|| format!("missing text argument '{key}'"))
}

impl Tools {
    pub fn new(root: &Path, approve: Approver) -> Result<Self> {
        let start = plain(&std::path::absolute(root)?);
        let root = root
            .canonicalize()
            .with_context(|| format!("workspace not found: {}", root.display()))?;
        ensure!(root.is_dir(), "the workspace must be a folder");
        Ok(Self { root, start, approve, command_timeout: Duration::from_secs(180), stop: Stop::default() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Run a file or shell tool. `None` means the name is not one of these.
    pub fn run(&mut self, name: &str, args: &Value) -> Option<Result<String>> {
        Some(match name {
            "read_file" => self.read_file(args),
            "list_files" => self.list_files(args),
            "search" => self.search(args),
            "edit_file" => self.edit_file(args),
            "run_command" => self.run_command(args),
            _ => return None,
        })
    }

    /// Turn a model-supplied path into a real one inside the workspace.
    fn resolve(&self, path: &str, write: bool) -> Result<PathBuf> {
        let rel = Path::new(path.trim());
        let outside = "path must be relative and inside the workspace";
        for c in rel.components() {
            match c {
                Component::Normal(n) => {
                    let n = n.to_string_lossy();
                    // Windows treats "a:b", "a." and "a " as other names for "a".
                    ensure!(!n.contains(':') && !n.ends_with(['.', ' ']), "invalid path: {path}");
                    ensure!(!(cfg!(windows) && write && is_device_name(&n)), "{path} is a reserved name on Windows");
                }
                Component::CurDir => {}
                _ => bail!("{outside}: {path}"),
            }
        }
        // Follow links on the part that exists, then check where it really is.
        let full = self.root.join(rel);
        let mut existing = full.as_path();
        while std::fs::symlink_metadata(existing).is_err() {
            existing = existing.parent().context(outside)?;
        }
        let real = existing.canonicalize().with_context(|| format!("cannot open {path}"))?;
        ensure!(real.starts_with(&self.root), "{outside}: {path}");
        let rest = full.strip_prefix(existing)?;
        let real = if rest.as_os_str().is_empty() { real } else { real.join(rest) };
        if write {
            let rel = real.strip_prefix(&self.root)?;
            let names: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
            // Git also treats a plain folder with a HEAD file as a repository, and a
            // repository's config can name programs to run.
            let in_repo = rel.ancestors().skip(1).any(|d| self.root.join(d).join("HEAD").is_file());
            ensure!(
                !in_repo
                    && names.last().is_some_and(|n| n != "head")
                    && !names.iter().any(|n| n == ".git" || n == ".localforge"),
                "{path} is protected"
            );
        }
        Ok(real)
    }

    fn read_file(&self, args: &Value) -> Result<String> {
        let path = arg(args, "path")?;
        let text = read_text(&self.resolve(path, false)?)?;
        let lines: Vec<&str> = text.lines().collect();
        let start = args["start"].as_u64().unwrap_or(1).max(1) as usize;
        if lines.is_empty() {
            return Ok(format!("[{path} is empty]"));
        }
        ensure!(start <= lines.len(), "{path} has only {} lines", lines.len());
        let last = args["end"].as_u64().map_or(usize::MAX, |e| e as usize);
        let end = last.clamp(start, lines.len()).min(start + MAX_LINES - 1);
        let shown = lines[start - 1..end].join("\n");
        Ok(format!("[{path} lines {start}-{end} of {}]\n{shown}", lines.len()))
    }

    fn list_files(&self, args: &Value) -> Result<String> {
        let dir = self.resolve(args["path"].as_str().unwrap_or("."), false)?;
        ensure!(dir.is_dir(), "not a folder");
        let mut out = Vec::new();
        self.walk(&dir, &mut |rel, _| {
            out.push(rel.to_owned());
            out.len() <= MAX_FILES
        })?;
        if out.len() > MAX_FILES {
            out[MAX_FILES] = format!("[stopped at {MAX_FILES} files; pass a folder in 'path' to see more]");
        }
        Ok(if out.is_empty() { "[no files]".into() } else { out.join("\n") })
    }

    fn search(&self, args: &Value) -> Result<String> {
        let needle = arg(args, "text")?.to_lowercase();
        ensure!(!needle.trim().is_empty(), "text is empty");
        let start = self.resolve(args["path"].as_str().unwrap_or("."), false)?;
        let (mut hits, mut skipped, mut unread) = (Vec::new(), Vec::new(), 0);
        let mut scan = |rel: &str, path: &Path| {
            if let Ok(text) = read_text(path) {
                for (i, line) in text.lines().enumerate() {
                    if line.to_lowercase().contains(&needle) {
                        let mut line = line.trim().to_owned();
                        if line.chars().count() > 200 {
                            // Scrub first, as in `target`. No secret is much longer than this.
                            line = scrub(&line.chars().take(4_000).collect::<String>()).0.chars().take(200).collect();
                        }
                        hits.push(format!("{rel}:{}: {line}", i + 1));
                        if hits.len() > MAX_HITS {
                            return false;
                        }
                    }
                }
            } else {
                unread += 1;
            }
            true
        };
        if start.is_file() {
            scan(&self.relative(&start), &start);
        } else {
            self.walk_noting(&start, &mut scan, &mut skipped)?;
        }
        if hits.is_empty() && (unread > 0 || !skipped.is_empty()) {
            // "No matches" alone would read as "this is used nowhere".
            let more = skipped.len().saturating_sub(5);
            skipped.truncate(5);
            if more > 0 {
                skipped.push(format!("{more} more folder(s)"));
            }
            if unread > 0 {
                skipped.push(format!("{unread} file(s) that are too large or not UTF-8 text"));
            }
            return Ok(format!("[no matches. Not searched: {}]", skipped.join(", ")));
        }
        if hits.len() > MAX_HITS {
            hits[MAX_HITS] = format!("[stopped at {MAX_HITS} matches; pass a folder or file in 'path' to see more]");
        }
        Ok(if hits.is_empty() { "[no matches]".into() } else { hits.join("\n") })
    }

    fn relative(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/")
    }

    /// Visit files in name order until `f` returns false. Links are not followed.
    fn walk(&self, dir: &Path, f: &mut dyn FnMut(&str, &Path) -> bool) -> Result<bool> {
        self.walk_noting(dir, f, &mut Vec::new())
    }

    /// The same, and collect the build folders that are left out. Their names are common
    /// enough that one can hold source code.
    fn walk_noting(&self, dir: &Path, f: &mut dyn FnMut(&str, &Path) -> bool, skipped: &mut Vec<String>) -> Result<bool> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            self.stop.check()?;
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() {
                if let Some(name) = SKIP_DIRS.iter().find(|d| e.file_name() == **d) {
                    if !name.starts_with('.') {
                        skipped.push(self.relative(&path));
                    }
                    continue;
                }
                // A folder we may not read must not hide the rest. A stop comes up again.
                if !self.walk_noting(&path, f, skipped).unwrap_or(true) {
                    return Ok(false);
                }
            } else if kind.is_file() && !f(&self.relative(&path), &path) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a link below `dir` with a watched name leads to `full` or to a folder around it.
    fn has_watched_link(&self, dir: &Path, full: &Path) -> bool {
        std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_symlink() => {
                    acts_by_itself(&self.relative(&path)) && path.canonicalize().is_ok_and(|real| full.starts_with(real))
                }
                Ok(t) => t.is_dir() && !SKIP_DIRS.iter().any(|d| e.file_name() == **d) && self.has_watched_link(&path, full),
                Err(_) => false,
            }
        })
    }

    /// `asked` is the path from the model, `full` is the file it leads to.
    fn allow_edit(&mut self, asked: &str, full: &Path, text: &str) -> Result<()> {
        let path = self.relative(full);
        // The project may hold a link such as AGENTS.md -> CLAUDE.md. Then both names count.
        let active = acts_by_itself(asked.trim()) || acts_by_itself(&path) || self.has_watched_link(&self.root, full);
        let allowed = !active || (self.approve)(Ask::Edit { path: &path, text });
        self.stop.check()?;
        ensure!(allowed, "the user declined this edit");
        Ok(())
    }

    fn edit_file(&mut self, args: &Value) -> Result<String> {
        let path = arg(args, "path")?;
        let (search, replace) = (arg(args, "search")?, arg(args, "replace")?);
        // Calls that were folded away show this marker, and a model may copy it.
        ensure!(!replace.trim_start().starts_with("[FOLDED turn="), "'replace' is the marker of folded text; write the text itself");
        let full = self.resolve(path, true)?;
        if search.trim().is_empty() {
            // A blank file has no text that 'search' could name.
            let blank = || read_text(&full).is_ok_and(|t| t.trim().is_empty());
            ensure!(!full.exists() || blank(), "{path} already exists; put the text to replace in 'search'");
            self.allow_edit(path, &full, replace)?;
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&full, replace)?;
            return Ok(format!("created {path}"));
        }
        let raw = read_text(&full)?;
        let unix = |s: &str| s.replace("\r\n", "\n");
        let old = unix(&raw);
        let new = apply_edit(&old, &unix(search), &unix(replace))?;
        let shown = changed_lines(&old, &new);
        self.allow_edit(path, &full, &shown)?;
        std::fs::write(&full, restore_endings(&raw, &new))?;
        Ok(format!("edited {path}. Check that this part now reads as intended:\n{shown}"))
    }

    fn run_command(&mut self, args: &Value) -> Result<String> {
        let command = arg(args, "command")?;
        let allowed = (self.approve)(Ask::Command(command));
        self.stop.check()?;
        ensure!(allowed, "the user declined this command");
        let mut cmd = if cfg!(windows) {
            let mut c = process::command("powershell");
            // The policy only applies to this process. Without it, `npm` is blocked by default.
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]);
            c.arg(format!("{PS_BEFORE}\n{command}\n{PS_AFTER}"));
            c
        } else {
            let mut c = process::command("sh");
            c.args(["-c", command]);
            c
        };
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if ["KEY", "TOKEN", "SECRET", "PASSWORD"].iter().any(|w| upper.contains(w)) {
                cmd.env_remove(&name);
            }
        }
        let mut child = cmd
            .current_dir(&self.start)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot start the shell")?;
        let out = drain(child.stdout.take());
        let err = drain(child.stderr.take());
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if self.stop.is_set() || start.elapsed() > self.command_timeout {
                stop_tree(&mut child);
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let text = [out.text(), err.text()].join("\n").trim().to_owned();
        match status {
            Some(s) if s.success() => Ok(format!("[exit 0]\n{text}")),
            Some(s) => bail!("[exit {}]\n{text}", s.code().unwrap_or(-1)),
            None if self.stop.is_set() => bail!("[stopped by the user]\n{text}"),
            None => bail!("[stopped after {} s]\n{text}", self.command_timeout.as_secs()),
        }
    }
}

/// The first and last bytes of a stream. The middle is dropped, so memory use is bounded.
#[derive(Default)]
struct Ends {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Ends {
    fn push(&mut self, mut bytes: &[u8]) {
        let n = bytes.len().min(KEEP - self.head.len());
        self.head.extend(&bytes[..n]);
        bytes = &bytes[n..];
        self.tail.extend(bytes);
        let extra = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..extra);
        self.dropped += extra;
    }
}

struct Output {
    ends: Arc<Mutex<Ends>>,
    done: Receiver<()>,
}

impl Output {
    /// A leftover background process can hold the pipe open, so do not wait for it to
    /// close. What has arrived by then is the answer.
    fn text(self) -> String {
        let _ = self.done.recv_timeout(Duration::from_secs(1));
        let mut e = self.ends.lock().unwrap_or_else(|p| p.into_inner());
        let mut all = std::mem::take(&mut e.head);
        if e.dropped > 0 {
            all.extend(format!("\n[... {} bytes left out ...]\n", e.dropped).bytes());
        }
        all.extend(&e.tail);
        String::from_utf8_lossy(&all).trim_end().to_owned()
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> Output {
    let ends = Arc::new(Mutex::new(Ends::default()));
    let (tx, done) = std::sync::mpsc::channel();
    let shared = ends.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        if let Some(mut p) = pipe {
            while let Ok(n @ 1..) = p.read(&mut buf) {
                shared.lock().unwrap_or_else(|p| p.into_inner()).push(&buf[..n]);
            }
        }
        let _ = tx.send(());
    });
    Output { ends, done }
}

/// Stop a command and everything it started.
pub fn stop_tree(child: &mut std::process::Child) {
    if cfg!(windows) {
        let _ = process::command("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
    } else {
        kill_tree(child);
    }
    let _ = child.wait();
}

/// The processes stay in our group, so Ctrl-C still reaches them. The shell goes first,
/// or it would start its next command. Not for Windows, where a parent id can be stale.
fn kill_tree(child: &mut std::process::Child) {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new();
    let what = ProcessRefreshKind::nothing().without_tasks();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, what);
    let mut tree = vec![Pid::from_u32(child.id())];
    let mut next = 0;
    while let Some(&parent) = tree.get(next) {
        tree.extend(sys.processes().values().filter(|p| p.parent() == Some(parent)).map(|p| p.pid()));
        next += 1;
    }
    let _ = child.kill();
    for p in tree[1..].iter().filter_map(|id| sys.process(*id)) {
        p.kill();
    }
}

/// Many Windows programs cannot start in a `\\?\C:\...` folder.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or(rest.into(), |share| format!(r"\\{share}").into()),
        None => p.to_owned(),
    }
}

fn read_text(path: &Path) -> Result<String> {
    let len = std::fs::metadata(path).context("file not found")?.len();
    ensure!(len <= MAX_FILE, "file is too large ({len} bytes)");
    String::from_utf8(std::fs::read(path).context("cannot read file")?)
        .ok()
        .context("not a UTF-8 text file")
}

/// Cut a tool's output to the usual limit, and to `tokens` if that is less.
pub fn shorten(s: &str, tokens: usize) -> String {
    clip_tokens(&clip(s, MAX_OUTPUT), tokens)
}

/// Keep the start and the end, which is where errors and summaries usually are. The result
/// is at most `max` characters with its marker, so the same limit does not cut it again.
fn clip(s: &str, max: usize) -> String {
    const MARKER: usize = 80;
    let (n, half) = (s.chars().count(), max.saturating_sub(MARKER) / 2);
    if n <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(half).collect();
    let middle: String = s.chars().skip(half).take(n - 2 * half).collect();
    let tail: String = s.chars().skip(n - half).collect();
    // An earlier cut left its marker in the middle. What it left out is missing here too.
    let count = middle.lines().filter_map(left_out).fold(n - 2 * half, usize::saturating_add);
    format!("{head}\n[... {count} characters left out ...]\n{tail}")
}

/// The number in a marker like the one `clip` writes.
fn left_out(line: &str) -> Option<usize> {
    line.strip_prefix("[... ")?.strip_suffix(" left out ...]")?.split(' ').next()?.parse().ok()
}

/// The same with a limit in estimated tokens. They follow from the bytes, so text with many
/// long characters at its ends can take more than one try.
fn clip_tokens(s: &str, max: usize) -> String {
    let (mut out, mut keep) = (s.to_owned(), s.chars().count());
    while keep > 0 && estimate_tokens(&out) > max {
        keep = keep * max / estimate_tokens(&out);
        out = clip(s, keep);
    }
    out
}

/// Whether `part` starts at more than one place in `text`, counting places that overlap.
fn repeats(text: &str, part: &str) -> bool {
    text.find(part).is_some_and(|i| {
        let next = i + part.chars().next().map_or(1, char::len_utf8);
        text[next..].contains(part)
    })
}

/// The edited region of `new` with a few lines around it. Seeing the result lets a model
/// notice leftovers, such as old code still sitting below its replacement.
fn changed_lines(old: &str, new: &str) -> String {
    const AROUND: usize = 6;
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let rest = a.len().min(b.len()) - same;
    let tail = a.iter().rev().zip(b.iter().rev()).take(rest).take_while(|(x, y)| x == y).count();
    let (from, to) = (same.saturating_sub(AROUND), (b.len() - tail + AROUND).min(b.len()));
    format!("[lines {}-{to} of {}]\n{}", from + 1, b.len(), b[from..to].join("\n"))
}

/// Bring back the Windows line endings of `old`. Lines before and after the edit keep the
/// ending they had, and the edit gets the one that most of the file uses.
fn restore_endings(old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let same = |(x, y): &(&&str, &&str)| x.replace("\r\n", "\n") == **y;
    let head = a.iter().zip(&b).take_while(same).count();
    let rest = a.len().min(b.len()) - head;
    let tail = a.iter().rev().zip(b.iter().rev()).take(rest).take_while(same).count();
    let edit = b[head..b.len() - tail].concat();
    let windows = old.matches("\r\n").count() * 2 > old.matches('\n').count();
    let edit = if windows { edit.replace('\n', "\r\n") } else { edit };
    [a[..head].concat(), edit, a[a.len() - tail..].concat()].concat()
}

/// Replace `search` with `replace`. If there is no exact match, compare lines without
/// their indentation, since small models often get that wrong. Never guesses between
/// several matches.
fn apply_edit(text: &str, search: &str, replace: &str) -> Result<String> {
    ensure!(!repeats(text, search), "the search text matches more than one place; include more lines");
    if let Some(at) = text.find(search) {
        let before = &text[text[..at].rfind('\n').map_or(0, |i| i + 1)..at];
        let partly_indented = !before.is_empty() && before.trim().is_empty();
        let one_line = !search.trim_end().contains('\n');
        // The next line would move up behind the indentation that stays.
        let joins = search.ends_with('\n') && !replace.ends_with('\n');
        ensure!(
            !partly_indented || !(joins || one_line && replace.trim_end().contains('\n')),
            "start the search text at the beginning of its line, with all of its indentation"
        );
        // A last newline that only the search text has is a slip, unless the edit removes lines.
        let end = if joins && !replace.is_empty() { "\n" } else { "" };
        return Ok(text.replacen(search, &format!("{replace}{end}"), 1));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let want: Vec<&str> = search.trim_matches('\n').split('\n').map(str::trim).collect();
    let found: Vec<usize> = (0..(lines.len() + 1).saturating_sub(want.len()))
        .filter(|&i| want.iter().zip(&lines[i..]).all(|(w, l)| *w == l.trim()))
        .collect();
    let [at] = found[..] else {
        if found.is_empty() {
            let first = want.iter().find(|w| !w.is_empty()).copied().unwrap_or_default();
            let hint = lines.iter().position(|l| l.trim() == first);
            let hint = hint.map_or(String::new(), |i| format!(" Its first line is on line {}.", i + 1));
            bail!("the search text was not found.{hint} Read the file again and copy it exactly");
        }
        bail!("the search text matches {} places; include more lines", found.len());
    };
    let new = if replace.is_empty() {
        vec![]
    } else {
        reindent(&lines[at..at + want.len()], search, replace)
            .context("the indentation does not match the file; read it again and copy it exactly")?
    };
    let mut out: Vec<&str> = lines[..at].to_vec();
    out.extend(new.iter().map(String::as_str));
    out.extend(&lines[at + want.len()..]);
    Ok(out.join("\n"))
}

/// Indent `replace` the way the file does. `search` shows how far off the model was. If
/// that is not the same for every line, there is no safe answer.
fn reindent(matched: &[&str], search: &str, replace: &str) -> Option<Vec<String>> {
    let indent = |l: &str| l[..l.len() - l.trim_start().len()].to_owned();
    let search: Vec<&str> = search.trim_matches('\n').split('\n').collect();
    let first = search.iter().position(|l| !l.trim().is_empty())?;
    let (real, given) = (indent(matched[first]), indent(search[first]));
    let shift = |l: &str| {
        if l.trim().is_empty() {
            return Some(l.to_owned());
        }
        match real.strip_suffix(&given) {
            Some(missing) => Some(format!("{missing}{l}")),
            None => l.strip_prefix(given.strip_suffix(&real)?).map(str::to_owned),
        }
    };
    let even = search.iter().zip(matched).all(|(s, m)| shift(s).is_some_and(|s| s.trim_end() == m.trim_end()));
    if !even {
        return None;
    }
    replace.trim_matches('\n').split('\n').map(shift).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(approve: bool) -> (Tools, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        (Tools::new(dir.path(), Box::new(move |_| approve)).unwrap(), dir)
    }

    fn call(t: &mut Tools, name: &str, args: Value) -> Result<String> {
        t.run(name, &args).unwrap()
    }

    /// The real path of a folder on a network drive has no drive letter. `cmd`, and so `npm`,
    /// cannot work there and quietly goes to the Windows folder. A junction is resolved the same way.
    #[cfg(windows)]
    #[test]
    fn commands_start_in_the_folder_as_the_user_named_it() {
        let (_, dir) = tools(true);
        let link = dir.path().join("link");
        std::fs::create_dir(dir.path().join("real")).unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(dir.path().join("real")).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let mut t = Tools::new(&link, Box::new(|_| true)).unwrap();
        let out = call(&mut t, "run_command", json!({"command": "cmd /c cd"})).unwrap();
        assert!(out.trim_end().ends_with("\\link"), "{out}");
        assert!(t.root().ends_with("real"));
        for (path, want) in [(r"\\?\C:\a", r"C:\a"), (r"\\?\UNC\server\share\a", r"\\server\share\a"), (r"\\server\share", r"\\server\share")] {
            assert_eq!(plain(Path::new(path)), Path::new(want));
        }
    }

    #[test]
    fn paths_cannot_leave_the_workspace_or_touch_protected_folders() {
        let (mut t, dir) = tools(true);
        let outside = dir.path().parent().unwrap().join("x").to_string_lossy().into_owned();
        for p in ["../x", "/etc/passwd", "a/../../x", "C:\\Windows\\win.ini", outside.as_str()] {
            assert!(call(&mut t, "read_file", json!({"path": p})).is_err(), "read {p}");
            let edit = json!({"path": p, "search": "", "replace": "x"});
            assert!(call(&mut t, "edit_file", edit).is_err(), "write {p}");
        }
        for p in [".git/hooks/x", ".GIT/config", ".localforge/x", ".git./x", "a.txt:s", "."] {
            let edit = json!({"path": p, "search": "", "replace": "x"});
            assert!(call(&mut t, "edit_file", edit).is_err(), "write {p}");
        }
    }

    #[test]
    fn reads_ranges_searches_and_lists() {
        let (mut t, _d) = tools(true);
        let r = call(&mut t, "read_file", json!({"path": "a.txt", "start": 2, "end": 2})).unwrap();
        assert_eq!(r, "[a.txt lines 2-2 of 3]\ntwo");
        assert!(call(&mut t, "read_file", json!({"path": "a.txt", "start": 9})).is_err());
        assert_eq!(call(&mut t, "search", json!({"text": "THREE"})).unwrap(), "a.txt:3: three");
        assert_eq!(call(&mut t, "list_files", json!({})).unwrap(), "a.txt");
        assert!(call(&mut t, "read_file", json!({})).is_err());
        assert!(t.run("nope", &json!({})).is_none());
    }

    #[test]
    fn edits_create_replace_and_keep_windows_line_endings() {
        let (mut t, d) = tools(true);
        let new = json!({"path": "src/n.rs", "search": "", "replace": "x"});
        call(&mut t, "edit_file", new.clone()).unwrap();
        assert!(call(&mut t, "edit_file", new).is_err(), "must not overwrite");
        for blank in ["", "\n"] {
            std::fs::write(d.path().join("blank.py"), blank).unwrap();
            call(&mut t, "edit_file", json!({"path": "blank.py", "search": "", "replace": "x"})).unwrap();
            assert_eq!(std::fs::read_to_string(d.path().join("blank.py")).unwrap(), "x");
        }
        std::fs::write(d.path().join("w.txt"), "a\r\nb\r\n").unwrap();
        call(&mut t, "edit_file", json!({"path": "w.txt", "search": "a\nb", "replace": "a\nc"})).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("w.txt")).unwrap(), "a\r\nc\r\n");
    }

    #[test]
    fn an_edit_keeps_the_line_endings_of_other_lines() {
        let (mut t, d) = tools(true);
        for (before, after) in [
            ("a\nb\r\nold\nc\nd", "a\nb\r\nnew\nmore\nc\nd"),
            ("a\r\nb\nold\r\nc\r\n", "a\r\nb\nnew\r\nmore\r\nc\r\n"),
            ("same\r\nold\nsame\n", "same\r\nnew\nmore\nsame\n"),
        ] {
            std::fs::write(d.path().join("w.txt"), before).unwrap();
            call(&mut t, "edit_file", json!({"path": "w.txt", "search": "old", "replace": "new\nmore"})).unwrap();
            assert_eq!(std::fs::read_to_string(d.path().join("w.txt")).unwrap(), after);
        }
        std::fs::write(d.path().join("w.txt"), "x\r\nx\nx\n").unwrap();
        call(&mut t, "edit_file", json!({"path": "w.txt", "search": "x\nx\nx\n", "replace": "x\n"})).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("w.txt")).unwrap(), "x\r\n");
    }

    #[test]
    fn loose_matching_fixes_indentation_but_never_guesses() {
        let src = "fn a() {\n    if x {\n        go();\n    }\n}\n";
        let out = apply_edit(src, "if x {\n    go();\n}", "if y {\n    stop();\n}").unwrap();
        assert_eq!(out, "fn a() {\n    if y {\n        stop();\n    }\n}\n");
        assert!(apply_edit("x\nx\n", "x", "y").is_err());
        assert!(apply_edit("  x\n x\n", "x ", "y").is_err());
        assert!(apply_edit("x\ny\nx\ny\nx\n", "x\ny\nx\n", "z").is_err(), "two places that overlap");
        let err = apply_edit(src, "if x {\nnope", "z").unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn an_edit_shows_leftover_code_around_it() {
        let (mut t, d) = tools(true);
        std::fs::write(d.path().join("p.py"), "def f(a):\n    return a - 1\n").unwrap();
        let edit = json!({"path": "p.py", "search": "def f(a):", "replace": "def f(a):\n    return a - 2"});
        let out = call(&mut t, "edit_file", edit).unwrap();
        assert!(out.contains("lines 1-3 of 3") && out.contains("return a - 2\n    return a - 1"), "{out}");
        assert_eq!(changed_lines("a\nb\nc", "a\nc"), "[lines 1-2 of 2]\na\nc");
        assert_eq!(changed_lines("a", ""), "[lines 1-0 of 0]\n");
    }

    #[test]
    fn commands_need_approval_report_exit_codes_and_time_out() {
        let (mut no, _d) = tools(false);
        assert!(call(&mut no, "run_command", json!({"command": "echo hi"})).is_err());
        let (mut t, _d2) = tools(true);
        let ok = call(&mut t, "run_command", json!({"command": "echo hi"})).unwrap();
        assert!(ok.contains("exit 0") && ok.contains("hi"));
        let bad = call(&mut t, "run_command", json!({"command": "exit 3"})).unwrap_err();
        assert!(bad.to_string().contains("exit 3"));
        t.command_timeout = Duration::from_millis(1500);
        let nap = if cfg!(windows) { "Start-Sleep 30" } else { "sleep 30" };
        let start = Instant::now();
        assert!(call(&mut t, "run_command", json!({"command": nap})).is_err());
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn the_target_of_a_call_never_holds_half_a_secret() {
        let command = format!("curl {}ghp_{}", "-v ".repeat(35), "a1B2".repeat(9));
        let shown = target("run_command", &json!({"command": command})).unwrap();
        assert!(shown.starts_with("curl -v") && !shown.contains("ghp_"), "{shown}");
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let s = format!("START{}END", "x".repeat(50_000));
        let c = clip(&s, MAX_OUTPUT);
        assert!(c.starts_with("START") && c.ends_with("END") && c.len() < 13_000);
        for s in [s, "\u{8aac}".repeat(4000) + &"x".repeat(4000)] {
            let n = estimate_tokens(&clip_tokens(&s, 2048));
            assert!((1900..=2048).contains(&n), "{n}");
        }
        assert!(clip_tokens(&"x".repeat(500), 1).len() < 60);
    }

    #[test]
    fn a_text_that_is_cut_again_still_says_how_much_is_missing() {
        let number = |s: &str| -> usize {
            let at = s.find("[... ").unwrap() + 5;
            s[at..].split(' ').next().unwrap().parse().unwrap()
        };
        let mut ends = Ends::default();
        ends.push(&vec![b'x'; 2_000_000]);
        let out = Output { ends: Arc::new(Mutex::new(ends)), done: std::sync::mpsc::channel().1 };
        let first = clip(&out.text(), MAX_OUTPUT);
        let second = clip_tokens(&format!("[exit 0]\n{first}"), 2000);
        for (s, max) in [(&first, MAX_OUTPUT), (&second, 7000)] {
            let (left_out, shown) = (number(s), s.matches('x').count());
            assert!(s.len() <= max && (left_out + shown).abs_diff(2_000_000) < 100, "{left_out} + {shown}");
        }
        assert_eq!(clip_tokens(&second, 2000), second, "a restored text is cut again");
        let fake = format!("[... {} characters left out ...]\n", usize::MAX).repeat(1000);
        assert!(clip(&fake, MAX_OUTPUT).len() <= MAX_OUTPUT);
    }

    #[test]
    fn loose_edits_shift_every_line_or_refuse() {
        let src = "class A:\n    def f(self):\n        return 1\n\n    def g(self):\n        return 2\n";
        let search = "    return 1\n\ndef g(self):\n    return 2";
        let out = apply_edit(src, search, &search.replace("return ", "return 1")).unwrap();
        assert_eq!(out, src.replace("return ", "return 1"));

        // Lines that only the replacement has move by the same amount.
        let src = "class A:\n    def f(self):\n        x = 1\n        return x\n";
        let out = apply_edit(src, "    x = 1\n    return x", "    return 1\n\ndef g(self):\n    return 2").unwrap();
        assert_eq!(out, "class A:\n    def f(self):\n        return 1\n\n    def g(self):\n        return 2\n");

        // One line, found part way into its indentation, does not say how to indent the rest.
        let cut = apply_edit(src, "    return x", "    return 1\n\ndef g(self):\n    return 2");
        assert!(cut.is_err(), "{cut:?}");
        let cut = apply_edit(src, "    return x\n", "    return 1\n\ndef g(self):\n    return 2\n");
        assert!(cut.is_err(), "{cut:?}");
        assert!(apply_edit(src, "return x", "return 1").is_ok());
        assert!(apply_edit(src, "x = 1\n", "x = 2\n").is_ok());
        // Without its newline, the indentation would end up in front of the next line.
        let cut = apply_edit(src, "x = 1\n", "");
        assert!(cut.is_err(), "{cut:?}");

        // The next line stays on its own line if only the search text ends with a newline.
        assert_eq!(apply_edit("a\n  b\nc\n", "  b\n", "  x\n  y").unwrap(), "a\n  x\n  y\nc\n");
        assert_eq!(apply_edit("a\n  b\nc\n", "  b\n", "").unwrap(), "a\nc\n");

        assert!(apply_edit(src, "\treturn x", "x").is_err(), "tabs cannot be matched to spaces");
        let mixed = apply_edit("    if x:\n        go()\n", "if x:\n\tgo()", "if y:\n\tgo()");
        assert!(mixed.is_err(), "{mixed:?}");

        assert_eq!(apply_edit("a\n  b\nc\n", "    b", "").unwrap(), "a\nc\n");
    }

    #[test]
    fn a_timeout_stops_everything_the_command_started() {
        let (mut t, d) = tools(true);
        t.command_timeout = Duration::from_millis(2500);
        let command = if cfg!(windows) {
            "Write-Output before; powershell -NoProfile -Command 'Start-Sleep 5; Set-Content late.txt x'; Write-Output x"
        } else {
            "echo before; (sleep 5; echo x > late.txt); echo x"
        };
        let err = call(&mut t, "run_command", json!({"command": command})).unwrap_err().to_string();
        assert!(err.contains("before"), "output was lost: {err}");
        std::thread::sleep(Duration::from_secs(4));
        assert!(!d.path().join("late.txt").exists(), "part of the command kept running");
    }

    #[test]
    fn a_stop_ends_a_command_and_keeps_its_output() {
        let (mut t, d) = tools(true);
        let command = if cfg!(windows) {
            "Write-Output before; powershell -NoProfile -Command 'Set-Content started x; Start-Sleep 3; Set-Content late.txt x'"
        } else {
            "echo before; (echo x > started; sleep 3; echo x > late.txt)"
        };
        let (stop, started) = (t.stop.clone(), d.path().join("started"));
        let user = std::thread::spawn(move || {
            while !started.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
            stop.set();
            Instant::now()
        });
        let err = call(&mut t, "run_command", json!({"command": command})).unwrap_err().to_string();
        assert!(user.join().unwrap().elapsed() < Duration::from_secs(3));
        assert!(err.contains("stopped by the user") && err.contains("before"), "{err}");
        std::thread::sleep(Duration::from_secs(3));
        assert!(!d.path().join("late.txt").exists(), "part of the command kept running");
        // Nothing else is changed after a stop, even if it was allowed.
        assert!(call(&mut t, "edit_file", json!({"path": "n.txt", "search": "", "replace": "x"})).is_err());
        assert!(!d.path().join("n.txt").exists() && call(&mut t, "list_files", json!({})).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_commands_report_the_programs_own_result() {
        let (mut t, _d) = tools(true);
        let mut run = |c: &str| call(&mut t, "run_command", json!({"command": c})).map_err(|e| e.to_string());
        let quiet = run("cmd /c 'echo warn 1>&2 & exit 0' 2>&1");
        assert!(quiet.as_ref().is_ok_and(|o| o.contains("warn")), "{quiet:?}");
        for c in ["cmd /c exit 7", "cmd /c 'echo warn 1>&2 & exit 7' 2>&1"] {
            assert!(run(c).unwrap_err().contains("[exit 7]"), "{c}");
        }
        assert!(run("Get-Item no-such-file").unwrap_err().contains("[exit 1]"));
        let text = run("Write-Output ([string][char]0xE9 + [char]0x2713)").unwrap();
        assert!(text.contains("\u{e9}\u{2713}"), "{text:?}");
        let spec = specs().into_iter().find(|s| s.name == "run_command").unwrap();
        assert!(spec.description.contains("PowerShell"), "the model is not told which shell it has");
    }

    #[test]
    fn output_is_kept_when_a_background_process_holds_the_pipe() {
        let (mut t, _d) = tools(true);
        let command = if cfg!(windows) {
            "Write-Output important; Start-Process -NoNewWindow powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 12'"
        } else {
            "echo important; sleep 12 &"
        };
        let out = call(&mut t, "run_command", json!({"command": command})).unwrap();
        assert!(out.contains("important"), "{out:?}");
    }

    #[test]
    fn a_folder_that_cannot_be_read_does_not_hide_the_others() {
        let (t, d) = tools(true);
        std::fs::create_dir(d.path().join("b")).unwrap();
        std::fs::write(d.path().join("c.txt"), "x").unwrap();
        let mut seen = Vec::new();
        let done = t.walk(t.root(), &mut |rel, _| {
            seen.push(rel.to_owned());
            let _ = std::fs::remove_dir(d.path().join("b")); // now reading "b" fails
            true
        });
        assert!(done.unwrap());
        assert_eq!(seen, ["a.txt", "c.txt"]);
        assert!(t.walk(&d.path().join("b"), &mut |_, _| true).is_err(), "the named folder must still report");
    }

    #[test]
    fn listings_say_when_they_are_incomplete() {
        let (mut t, d) = tools(true);
        std::fs::create_dir(d.path().join("docs")).unwrap();
        for i in 0..299 {
            std::fs::write(d.path().join(format!("docs/{i:03}.md")), "needle\n").unwrap();
        }
        let list = call(&mut t, "list_files", json!({})).unwrap();
        assert!(list.lines().count() == 300 && !list.contains("[stopped"), "300 of 300 is complete");
        std::fs::write(d.path().join("z.txt"), "needle\n").unwrap();
        let list = call(&mut t, "list_files", json!({})).unwrap();
        assert!(list.lines().last().unwrap().starts_with("[stopped at 300 files"), "{list}");
        let hits = call(&mut t, "search", json!({"text": "needle"})).unwrap();
        assert!(hits.lines().last().unwrap().starts_with("[stopped at 60 matches"), "{hits}");
    }

    fn create(t: &mut Tools, path: &str) -> Result<String> {
        call(t, "edit_file", json!({"path": path, "search": "", "replace": "x"}))
    }

    #[test]
    fn git_folders_are_protected_at_any_depth() {
        let (mut t, d) = tools(true);
        std::fs::create_dir_all(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
        std::fs::create_dir_all(d.path().join("fixture.git")).unwrap();
        std::fs::write(d.path().join("fixture.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        for p in ["docs/.git/config", "docs/.GIT/HEAD", "a/b/.localforge/x", "docs/HEAD", "fixture.git/config"] {
            assert!(create(&mut t, p).is_err(), "wrote {p}");
        }
        let edit = json!({"path": "sub/.git", "search": "../.git/modules/sub", "replace": "../fake"});
        assert!(call(&mut t, "edit_file", edit).is_err(), "repointed a submodule");
        assert!(create(&mut t, "docs/header.md").is_ok() && create(&mut t, ".gitattributes").is_ok());
    }

    #[test]
    fn files_that_act_by_themselves_need_approval() {
        let (mut no, _d) = tools(false);
        for p in ["AGENTS.md", "agents.MD", ".vscode/tasks.json", "web/.husky/pre-commit", ".cargo/config.toml", ".envrc", "build.rs", ".github/workflows/ci.yml"] {
            assert!(create(&mut no, p).is_err(), "wrote {p} without approval");
        }
        assert!(create(&mut no, "src/lib.rs").is_ok());
        assert!(create(&mut tools(true).0, "AGENTS.md").is_ok());
    }

    #[test]
    #[cfg(windows)]
    fn device_names_are_refused() {
        let (mut t, _d) = tools(true);
        for p in ["NUL", "con.txt", "src/aux.rs", "COM1", "LPT\u{b9}", "CONIN$"] {
            assert!(create(&mut t, p).is_err(), "created {p}");
        }
        for p in ["console.txt", "com10", "null.rs", "auxiliary.rs"] {
            assert!(create(&mut t, p).is_ok(), "refused {p}");
        }
    }

    fn memory() -> u64 {
        let pid = sysinfo::get_current_pid().unwrap();
        let mut s = sysinfo::System::new();
        s.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        s.process(pid).map_or(0, |p| p.memory())
    }

    #[test]
    fn endless_output_does_not_fill_memory() {
        let (mut t, _d) = tools(true);
        let command = if cfg!(windows) {
            "$b = [byte[]](,120 * 1048576); $o = [Console]::OpenStandardOutput(); 1..300 | % { $o.Write($b, 0, $b.Length) }"
        } else {
            "head -c 314572800 /dev/zero | tr '\\0' x"
        };
        let before = memory();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let peak = done.clone();
        std::thread::spawn(move || loop {
            peak.fetch_max(memory(), std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        });
        assert!(call(&mut t, "run_command", json!({"command": command})).unwrap().len() < 2 * KEEP + 100);
        let grown = done.load(std::sync::atomic::Ordering::Relaxed).saturating_sub(before);
        assert!(grown < 128 << 20, "grew by {} MiB", grown >> 20);
    }
}
