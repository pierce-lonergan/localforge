//! File and shell tools. File access is confined to the workspace. Commands are not
//! sandboxed yet, so each one needs approval unless the user opts out.

use anyhow::{Context, Result, bail, ensure};
use localforge_memory::prefix::ToolSpec;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_FILE: u64 = 2 << 20;
const MAX_OUTPUT: usize = 12_000;
const MAX_LINES: usize = 300;
const SKIP_DIRS: &[&str] = &[".git", ".localforge", "target", "node_modules", ".venv", "dist"];

pub type Approver = Box<dyn FnMut(&str) -> bool>;

pub struct Tools {
    root: PathBuf,
    approve: Approver,
    pub command_timeout: Duration,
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
        spec(5, "run_command", "Run a shell command in the workspace, such as a build or test.",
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
pub fn target(args: &Value) -> Option<String> {
    ["path", "command", "text", "query", "name"]
        .iter()
        .find_map(|k| args[*k].as_str())
        .map(|s| s.chars().take(120).collect())
}

pub fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().with_context(|| format!("missing text argument '{key}'"))
}

impl Tools {
    pub fn new(root: &Path, approve: Approver) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("workspace not found: {}", root.display()))?;
        ensure!(root.is_dir(), "the workspace must be a folder");
        Ok(Self { root, approve, command_timeout: Duration::from_secs(180) })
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
            let first = real.strip_prefix(&self.root)?.components().next();
            let first = first.map(|c| c.as_os_str().to_string_lossy().to_lowercase());
            ensure!(
                !matches!(first.as_deref(), None | Some(".git" | ".localforge")),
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
        Ok(clip(&format!(
            "[{path} lines {start}-{end} of {}]\n{}",
            lines.len(),
            lines[start - 1..end].join("\n")
        )))
    }

    fn list_files(&self, args: &Value) -> Result<String> {
        let dir = self.resolve(args["path"].as_str().unwrap_or("."), false)?;
        ensure!(dir.is_dir(), "not a folder");
        let mut out = Vec::new();
        self.walk(&dir, &mut |rel, _| {
            out.push(rel.to_owned());
            out.len() < 300
        })?;
        Ok(if out.is_empty() { "[no files]".into() } else { out.join("\n") })
    }

    fn search(&self, args: &Value) -> Result<String> {
        let needle = arg(args, "text")?.to_lowercase();
        ensure!(!needle.trim().is_empty(), "text is empty");
        let start = self.resolve(args["path"].as_str().unwrap_or("."), false)?;
        let mut hits = Vec::new();
        let mut scan = |rel: &str, path: &Path| {
            if let Ok(text) = read_text(path) {
                for (i, line) in text.lines().enumerate() {
                    if line.to_lowercase().contains(&needle) {
                        let line: String = line.trim().chars().take(200).collect();
                        hits.push(format!("{rel}:{}: {line}", i + 1));
                        if hits.len() >= 60 {
                            return false;
                        }
                    }
                }
            }
            true
        };
        if start.is_file() {
            scan(&self.relative(&start), &start);
        } else {
            self.walk(&start, &mut scan)?;
        }
        Ok(if hits.is_empty() { "[no matches]".into() } else { hits.join("\n") })
    }

    fn relative(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().replace('\\', "/")
    }

    /// Visit files in name order until `f` returns false. Links are not followed.
    fn walk(&self, dir: &Path, f: &mut dyn FnMut(&str, &Path) -> bool) -> Result<bool> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let kind = e.file_type()?;
            let path = e.path();
            if kind.is_dir() {
                let skip = SKIP_DIRS.iter().any(|d| e.file_name() == *d);
                if !skip && !self.walk(&path, f)? {
                    return Ok(false);
                }
            } else if kind.is_file() && !f(&self.relative(&path), &path) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn edit_file(&self, args: &Value) -> Result<String> {
        let path = arg(args, "path")?;
        let (search, replace) = (arg(args, "search")?, arg(args, "replace")?);
        let full = self.resolve(path, true)?;
        if search.trim().is_empty() {
            ensure!(!full.exists(), "{path} already exists; put the text to replace in 'search'");
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&full, replace)?;
            return Ok(format!("created {path}"));
        }
        let old = read_text(&full)?;
        let crlf = old.contains("\r\n");
        let unix = |s: &str| s.replace("\r\n", "\n");
        let old = unix(&old);
        let new = apply_edit(&old, &unix(search), &unix(replace))?;
        let shown = changed_lines(&old, &new);
        std::fs::write(&full, if crlf { new.replace('\n', "\r\n") } else { new })?;
        Ok(clip(&format!("edited {path}. Check that this part now reads as intended:\n{shown}")))
    }

    fn run_command(&mut self, args: &Value) -> Result<String> {
        let command = arg(args, "command")?;
        if !(self.approve)(command) {
            bail!("the user declined this command");
        }
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
            c
        } else {
            let mut c = Command::new("sh");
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
            .current_dir(plain(&self.root))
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
            if start.elapsed() > self.command_timeout {
                stop_tree(&mut child);
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // A leftover background process can hold the pipes open, so do not wait forever.
        let grab = |rx: std::sync::mpsc::Receiver<Vec<u8>>| {
            let bytes = rx.recv_timeout(Duration::from_secs(3)).unwrap_or_default();
            String::from_utf8_lossy(&bytes).trim_end().to_owned()
        };
        let text = [grab(out), grab(err)].join("\n");
        let text = clip(text.trim());
        match status {
            Some(s) if s.success() => Ok(format!("[exit 0]\n{text}")),
            Some(s) => bail!("[exit {}]\n{text}", s.code().unwrap_or(-1)),
            None => bail!("[stopped after {} s]\n{text}", self.command_timeout.as_secs()),
        }
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

fn stop_tree(child: &mut std::process::Child) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Many Windows programs cannot start in a `\\?\C:\...` folder.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p.to_owned(),
    }
}

fn read_text(path: &Path) -> Result<String> {
    let len = std::fs::metadata(path).context("file not found")?.len();
    ensure!(len <= MAX_FILE, "file is too large ({len} bytes)");
    String::from_utf8(std::fs::read(path).context("cannot read file")?)
        .ok()
        .context("not a UTF-8 text file")
}

/// Keep the start and the end, which is where errors and summaries usually are.
fn clip(s: &str) -> String {
    let n = s.chars().count();
    if n <= MAX_OUTPUT {
        return s.to_owned();
    }
    let head: String = s.chars().take(MAX_OUTPUT / 2).collect();
    let tail: String = s.chars().skip(n - MAX_OUTPUT / 2).collect();
    format!("{head}\n[... {} characters left out ...]\n{tail}", n - MAX_OUTPUT)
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

/// Replace `search` with `replace`. If there is no exact match, compare lines without
/// their indentation, since small models often get that wrong. Never guesses between
/// several matches.
fn apply_edit(text: &str, search: &str, replace: &str) -> Result<String> {
    match text.matches(search).count() {
        1 => return Ok(text.replacen(search, replace, 1)),
        0 => {}
        n => bail!("the search text matches {n} places; include more lines"),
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
    let indent = |l: &str| l[..l.len() - l.trim_start().len()].to_owned();
    let pick = |ls: &[&str]| ls.iter().find(|l| !l.trim().is_empty()).map(|l| indent(l));
    let real = pick(&lines[at..at + want.len()]).unwrap_or_default();
    let given = pick(&search.split('\n').collect::<Vec<_>>()).unwrap_or_default();
    let new: Vec<String> = replace
        .trim_matches('\n')
        .split('\n')
        .map(|l| match l.strip_prefix(given.as_str()) {
            Some(rest) if !l.trim().is_empty() => format!("{real}{rest}"),
            _ => l.to_owned(),
        })
        .collect();
    let mut out: Vec<&str> = lines[..at].to_vec();
    out.extend(new.iter().map(String::as_str));
    out.extend(&lines[at + want.len()..]);
    Ok(out.join("\n"))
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
        std::fs::write(d.path().join("w.txt"), "a\r\nb\r\n").unwrap();
        call(&mut t, "edit_file", json!({"path": "w.txt", "search": "a\nb", "replace": "a\nc"})).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("w.txt")).unwrap(), "a\r\nc\r\n");
    }

    #[test]
    fn loose_matching_fixes_indentation_but_never_guesses() {
        let src = "fn a() {\n    if x {\n        go();\n    }\n}\n";
        let out = apply_edit(src, "if x {\n    go();\n}", "if y {\n    stop();\n}").unwrap();
        assert_eq!(out, "fn a() {\n    if y {\n        stop();\n    }\n}\n");
        assert!(apply_edit("x\nx\n", "x", "y").is_err());
        assert!(apply_edit("  x\n x\n", "x ", "y").is_err());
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
    fn long_output_keeps_both_ends() {
        let s = format!("START{}END", "x".repeat(50_000));
        let c = clip(&s);
        assert!(c.starts_with("START") && c.ends_with("END") && c.len() < 13_000);
    }
}
