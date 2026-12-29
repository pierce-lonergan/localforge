//! Runs the real program.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn localforge(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_localforge"));
    c.envs(["LOCALAPPDATA", "XDG_DATA_HOME"].map(|k| (k, home))).stdin(Stdio::null());
    c
}

/// A model file with one empty layer, enough for the planner.
fn tiny_model() -> Vec<u8> {
    fn s(b: &mut Vec<u8>, t: &str) {
        b.extend((t.len() as u64).to_le_bytes());
        b.extend(t.as_bytes());
    }
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(1u64.to_le_bytes());
    b.extend(3u64.to_le_bytes());
    s(&mut b, "general.architecture");
    b.extend(8u32.to_le_bytes());
    s(&mut b, "toy");
    for key in ["toy.block_count", "toy.attention.head_count"] {
        s(&mut b, key);
        b.extend(4u32.to_le_bytes());
        b.extend(1u32.to_le_bytes());
    }
    s(&mut b, "blk.0.x");
    b.extend(1u32.to_le_bytes());
    b.extend(8u64.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.resize(b.len().next_multiple_of(32) + 32, 0);
    b
}

/// A script that starts `bin` as a second process, as some installers set up.
fn wrapper(dir: &Path, bin: &Path) -> std::path::PathBuf {
    let (name, text) = if cfg!(windows) {
        ("server.cmd", format!("@\"{}\" %*\r\n", bin.display()))
    } else {
        ("server.sh", format!("#!/bin/sh\n\"{}\" \"$@\"\nexit $?\n", bin.display()))
    };
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path
}

#[test]
fn the_model_server_stops_when_localforge_is_killed_or_done() {
    let mut launches = Vec::new();
    for (kill, wrapped) in [(true, false), (false, false), (true, true), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("m.gguf");
        std::fs::write(&model, tiny_model()).unwrap();
        // Writes its port next to the model, and exits by itself after 60 s.
        let bin = Path::new(env!("CARGO_BIN_EXE_localforge")).parent().unwrap();
        let bin = bin.join("examples").join(format!("stand_in_server{}", std::env::consts::EXE_SUFFIX));
        let bin = if wrapped { wrapper(dir.path(), &bin) } else { bin };
        let mut c = localforge(dir.path());
        if !kill {
            c.env("STAND_IN_REFUSES", "1"); // the run ends with an error right away
        }
        c.args(["run", "hello", "--workspace"]).arg(dir.path()).arg("--gguf").arg(&model);
        let mut run = c.arg("--server-bin").arg(bin).stderr(Stdio::null()).spawn().unwrap();
        let start = Instant::now();
        let port: u16 = loop {
            let port = std::fs::read_to_string(dir.path().join("port")).ok().and_then(|p| p.parse().ok());
            if let Some(p) = port {
                break p;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the stand-in did not start");
            std::thread::sleep(Duration::from_millis(50));
        };
        // The system accepts at once for a live server. Windows takes 2 s to report a dead one.
        let up = || std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300)).is_ok();
        if kill {
            assert!(up());
            run.kill().unwrap();
        }
        run.wait().unwrap();
        assert!(dir.path().join("localforge/projects").is_dir(), "the notes went to the user's own data folder");
        let ended = Instant::now();
        while up() {
            assert!(ended.elapsed() < Duration::from_secs(10), "the server is still running (kill: {kill}, wrapped: {wrapped})");
            std::thread::sleep(Duration::from_millis(100));
        }
        launches.push(std::fs::read_to_string(dir.path().join("launch")).unwrap());
    }
    assert!(launches.iter().all(|l| l.starts_with("127.0.0.1 ")), "other machines can reach the server");
    assert_ne!(launches[0], launches[1], "the key has to be new for each launch");
}

#[test]
fn doctor_finds_the_server_that_run_would_use() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("my-server");
    std::fs::write(&bin, "x").unwrap();
    let out = localforge(dir.path()).arg("doctor").env("LOCALFORGE_LLAMA_SERVER", &bin).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("my-server"), "{text}");
}

#[test]
fn doctor_suggests_ollama_only_where_its_copy_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let out = localforge(dir.path()).arg("doctor").env("PATH", dir.path()).env_remove("LOCALFORGE_LLAMA_SERVER").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("llama-server: not found (install llama.cpp"), "{text}");
    assert_eq!(text.contains("Ollama"), cfg!(windows), "{text}");
}
