//! Starts llama-server on a private port and stops it again.

use crate::event::{Event, State};
use crate::gguf::Gguf;
use crate::llm::Client;
use crate::plan::{self, Plan, Shape};
use crate::process;
use crate::stop::Stop;
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// Big models on slow or external drives take minutes to load. A server that fails is
/// noticed right away, so this only bounds one that hangs.
const LOAD_LIMIT: Duration = Duration::from_secs(30 * 60);

/// Hidden first argument that makes this program act as a server guard.
pub const GUARD: &str = "__guard-server";

/// Run the server until it ends or our own input closes. The system closes that pipe
/// however LocalForge ends, including when it is killed, so no server is left behind.
pub fn guard(command: &[std::ffi::OsString]) -> Result<()> {
    let (bin, args) = command.split_first().context("missing server program")?;
    let mut server = process::command(bin).args(args).stdin(Stdio::null()).spawn()?;
    let (tx, closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        let _ = tx.send(());
    });
    loop {
        if let Some(status) = server.try_wait()? {
            std::process::exit(status.code().unwrap_or(1));
        }
        if closed.recv_timeout(Duration::from_millis(200)).is_ok() {
            // It may be a wrapper script that started the real server.
            crate::tools::stop_tree(&mut server);
            return Ok(());
        }
    }
}

/// Between the error and the end of the server's log, when the server ends too early.
pub(crate) const LOG_TAIL: &str = ". Last log lines:\n";

pub struct Server {
    child: Child,
    pub client: Client,
}

/// What is needed to serve a model.
pub struct Launch {
    pub bin: PathBuf,
    pub model: PathBuf,
    pub plan: Plan,
}

impl Launch {
    /// Plan for the memory that is free now, and look for llama-server unless it is given.
    pub fn new(model: &Path, ctx: u64, bin: Option<&Path>) -> Result<Self> {
        let plan = Plan::new(&Shape::from_gguf(&Gguf::open(model)?)?, plan::gpu().map_or(0, |g| g.free), ctx);
        let bin = find_binary(bin).context("llama-server not found; install llama.cpp or pass --server-bin")?;
        Ok(Self { bin, model: model.to_owned(), plan })
    }

    /// Start the server and wait until the model is loaded. Reports the seconds so far.
    pub fn start(&self, stop: &Stop, on_event: &mut dyn FnMut(Event)) -> Result<Server> {
        let Self { bin, model, plan } = self;
        ensure!(model.is_file(), "model file not found: {}", model.display());
        let log = &std::env::temp_dir().join(format!("localforge-server-{}.log", std::process::id()));
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let mut key = [0u8; 24];
        getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
        let key: String = key.iter().map(|b| format!("{b:02x}")).collect();

        let out = File::create(log)?;
        // A second copy of this program watches the server, see `guard`.
        let mut cmd = process::command(std::env::current_exe()?);
        cmd.arg(GUARD)
            .arg(bin)
            .arg("-m")
            .arg(model)
            .args(plan.args())
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            // Passed by environment so it does not show up in process listings.
            .env("LLAMA_API_KEY", &key)
            .stdin(Stdio::piped())
            .stdout(out.try_clone()?)
            .stderr(out);
        if let Some(backend) = cuda_backend(bin) {
            cmd.env("GGML_BACKEND_PATH", &backend);
            if let Some(dir) = backend.parent() {
                let old = std::env::var_os("PATH").unwrap_or_default();
                let paths = std::iter::once(dir.to_owned()).chain(std::env::split_paths(&old));
                cmd.env("PATH", std::env::join_paths(paths)?);
            }
        }
        let child = cmd.spawn().with_context(|| format!("cannot start {}", bin.display()))?;
        let client = Client::new(&format!("http://127.0.0.1:{port}"), Some(key), false)?;
        let mut server = Server { child, client };
        server.wait_ready(LOAD_LIMIT, log, stop, on_event)?;
        Ok(server)
    }
}

impl Server {
    fn wait_ready(&mut self, limit: Duration, log: &Path, stop: &Stop, on_event: &mut dyn FnMut(Event)) -> Result<()> {
        let start = Instant::now();
        let mut told = None;
        while start.elapsed() < limit {
            stop.check()?;
            let seconds = Some(start.elapsed().as_secs());
            if told != seconds {
                told = seconds;
                on_event(Event::Status { state: State::LoadingModel, seconds });
            }
            if let Some(status) = self.child.try_wait()? {
                // The log can hold file names in another encoding.
                let text = std::fs::read(log).unwrap_or_default();
                let text = String::from_utf8_lossy(&text);
                let lines: Vec<&str> = text.lines().collect();
                let tail = lines[lines.len().saturating_sub(12)..].join("\n");
                bail!("llama-server stopped early ({status}){LOG_TAIL}{tail}");
            }
            if self.client.healthy() {
                ensure!(
                    self.client.server_knows_key()?,
                    "something other than llama-server answered on its port"
                );
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        bail!("llama-server was not ready after {} s, see {}", limit.as_secs(), log.display())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closing the pipe tells the guard to stop the server. Killing the guard would not.
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

/// A program on PATH. An empty or relative entry means the current folder, which may be an
/// untrusted project, so those are skipped.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
}

/// Look for llama-server: explicit path, then PATH, then the copy inside Ollama.
pub fn find_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        // A bare name would be searched for on PATH instead of using the file that was checked.
        return std::path::absolute(p).ok().filter(|p| p.is_file());
    }
    on_path("llama-server").or_else(|| {
        let ollama = Path::new(&std::env::var_os("LOCALAPPDATA")?).join("Programs/Ollama/lib/ollama");
        Some(ollama.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file())
    })
}

/// Ollama keeps its CUDA backends in subfolders that llama-server does not search.
fn cuda_backend(bin: &Path) -> Option<PathBuf> {
    let dir = bin.parent()?;
    ["cuda_v13", "cuda_v12"]
        .iter()
        .map(|v| dir.join(v).join("ggml-cuda.dll"))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// A stand-in for a llama-server that lost its port and has not exited yet, while
    /// another program answers there.
    #[test]
    fn an_impostor_on_the_port_is_refused() {
        use std::io::{Read, Write};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || for s in l.incoming() {
            let mut s = s.unwrap();
            let _ = s.read(&mut [0; 4096]);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok");
        });
        // Like the guard, it ends when its input closes.
        let (shell, wait) = if cfg!(windows) { ("powershell", ["-Command", "[Console]::In.ReadToEnd()"]) } else { ("sh", ["-c", "cat"]) };
        let child = Command::new(shell).args(wait).stdin(Stdio::piped()).spawn().unwrap();
        let client = Client::new(&url, Some("right".into()), false).unwrap();
        let mut server = Server { child, client };
        assert!(server.wait_ready(Duration::from_secs(5), Path::new("none"), &Stop::default(), &mut |_| {}).is_err());
    }

    #[test]
    fn a_stop_ends_the_wait_for_a_model_and_its_server() {
        let (shell, wait) = if cfg!(windows) { ("powershell", ["-Command", "[Console]::In.ReadToEnd()"]) } else { ("sh", ["-c", "cat"]) };
        let child = Command::new(shell).args(wait).stdin(Stdio::piped()).spawn().unwrap();
        let mut server = Server { child, client: Client::new("http://127.0.0.1:9", None, false).unwrap() };
        let (stop, mut seen) = (Stop::default(), Vec::new());
        let flag = stop.clone();
        let mut on_event = |e| {
            if matches!(e, Event::Status { state: State::LoadingModel, seconds: Some(1..) }) {
                flag.set();
            }
            seen.push(e);
        };
        let start = Instant::now();
        let err = server.wait_ready(Duration::from_secs(60), Path::new("none"), &stop, &mut on_event).unwrap_err();
        assert!(err.is::<crate::stop::Stopped>() && !seen.is_empty(), "{err}");
        drop(server);
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    /// A bare name would be searched for on PATH instead of using the file that was checked.
    #[test]
    fn a_server_given_by_name_becomes_a_full_path() {
        assert!(find_binary(Some(Path::new("Cargo.toml"))).unwrap().is_absolute());
    }

    #[test]
    fn a_failed_start_shows_the_log_even_if_it_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(&log, b"cannot allocate buffer for caf\xe9.gguf\n").unwrap();
        let child = Command::new(if cfg!(windows) { "hostname" } else { "true" }).stdout(Stdio::null()).spawn().unwrap();
        let client = Client::new("http://127.0.0.1:9", None, false).unwrap();
        let err = Server { child, client }.wait_ready(Duration::from_secs(20), &log, &Stop::default(), &mut |_| {}).unwrap_err().to_string();
        assert!(err.contains("cannot allocate buffer"), "{err}");
    }

    #[test]
    #[ignore = "started by the_current_folder_is_not_searched_for_llama_server"]
    fn print_found_server() {
        println!("FOUND={:?}", find_binary(None));
    }

    /// What `find_binary` prints in a process with these settings.
    fn found(folder: &Path, path: &std::ffi::OsStr, local: &Path) -> String {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "server::tests::print_found_server", "--ignored", "--nocapture"])
            .current_dir(folder)
            .env("PATH", path)
            .env("LOCALAPPDATA", local)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn the_current_folder_is_not_searched_for_llama_server() {
        let (repo, empty) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(repo.path().join(format!("llama-server{}", std::env::consts::EXE_SUFFIX)), "x").unwrap();
        for entry in ["", "."] {
            let path = std::env::join_paths([empty.path().as_os_str(), std::ffi::OsStr::new(entry)]).unwrap();
            let text = found(repo.path(), &path, empty.path());
            assert!(text.contains("FOUND=None"), "PATH entry {entry:?}: {text}");
        }
    }

    #[test]
    fn the_copy_that_ships_with_ollama_is_found() {
        let (local, empty) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let dir = local.path().join("Programs/Ollama/lib/ollama");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX)), "x").unwrap();
        let text = found(empty.path(), empty.path().as_os_str(), local.path());
        assert!(text.contains("FOUND=Some") && text.contains("Ollama"), "{text}");
    }
}
