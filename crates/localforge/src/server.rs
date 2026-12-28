//! Starts llama-server on a private port and stops it again.

use crate::llm::Client;
use crate::plan::Plan;
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
    let mut server = Command::new(bin).args(args).stdin(Stdio::null()).spawn()?;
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
            let _ = server.kill();
            let _ = server.wait();
            return Ok(());
        }
    }
}

pub struct Server {
    child: Child,
    pub client: Client,
}

impl Server {
    pub fn start(bin: &Path, model: &Path, plan: &Plan, log: &Path) -> Result<Self> {
        ensure!(model.is_file(), "model file not found: {}", model.display());
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let mut key = [0u8; 24];
        getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
        let key: String = key.iter().map(|b| format!("{b:02x}")).collect();

        let out = File::create(log)?;
        // A second copy of this program watches the server, see `guard`.
        let mut cmd = Command::new(std::env::current_exe()?);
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
        let mut server = Self { child, client };
        server.wait_ready(LOAD_LIMIT, log)?;
        Ok(server)
    }

    fn wait_ready(&mut self, limit: Duration, log: &Path) -> Result<()> {
        let start = Instant::now();
        let mut next_note = Duration::from_secs(20);
        while start.elapsed() < limit {
            if start.elapsed() > next_note {
                eprintln!("  still loading the model ({} s)", start.elapsed().as_secs());
                next_note += Duration::from_secs(30);
            }
            if let Some(status) = self.child.try_wait()? {
                let text = std::fs::read_to_string(log).unwrap_or_default();
                let lines: Vec<&str> = text.lines().collect();
                let tail = lines[lines.len().saturating_sub(12)..].join("\n");
                bail!("llama-server stopped early ({status}). Last log lines:\n{tail}");
            }
            if self.client.healthy() {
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

/// Look for llama-server: explicit path, then PATH, then the copy inside Ollama.
pub fn find_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_owned());
    }
    let exe = format!("llama-server{}", std::env::consts::EXE_SUFFIX);
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join(&exe));
    let ollama = std::env::var_os("LOCALAPPDATA")
        .map(|d| Path::new(&d).join("Programs/Ollama/lib/ollama").join(&exe));
    on_path.chain(ollama).find(|p| p.is_file())
}

/// Ollama keeps its CUDA backends in subfolders that llama-server does not search.
fn cuda_backend(bin: &Path) -> Option<PathBuf> {
    let dir = bin.parent()?;
    ["cuda_v13", "cuda_v12"]
        .iter()
        .map(|v| dir.join(v).join("ggml-cuda.dll"))
        .find(|p| p.is_file())
}
