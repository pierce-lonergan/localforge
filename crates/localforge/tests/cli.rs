//! Runs the real program.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn localforge(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_localforge"));
    c.env("LOCALFORGE_HOME", home).stdin(Stdio::null());
    c
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Passes if the flag is gone or if it works, but not if it saves a note nobody can find.
#[test]
fn a_global_note_is_visible_in_another_project() {
    let (home, a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let memory = |dir: &Path, rest: &[&str]| {
        localforge(home.path()).args(["memory", "--workspace"]).arg(dir).args(rest).output().unwrap()
    };
    if !memory(a.path(), &["add", "--global", "always indent with tabs in every repo"]).status.success() {
        return;
    }
    let found = text(&memory(b.path(), &["recall", "indent with tabs"]));
    assert!(found.contains("always indent with tabs"), "{found}");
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

#[test]
fn the_model_server_stops_when_localforge_is_killed_or_done() {
    for kill in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("m.gguf");
        std::fs::write(&model, tiny_model()).unwrap();
        // Writes its port next to the model, and exits by itself after 60 s.
        let bin = Path::new(env!("CARGO_BIN_EXE_localforge")).parent().unwrap();
        let bin = bin.join("examples").join(format!("stand_in_server{}", std::env::consts::EXE_SUFFIX));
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
        let up = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
        if kill {
            assert!(up());
            run.kill().unwrap();
        }
        run.wait().unwrap();
        let ended = Instant::now();
        while up() {
            assert!(ended.elapsed() < Duration::from_secs(10), "the server is still running (kill: {kill})");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
