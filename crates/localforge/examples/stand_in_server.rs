//! Stands in for llama-server in tests: healthy, but never answers a chat request,
//! or refuses it if STAND_IN_REFUSES is set.

use std::io::{Read, Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let after = |flag: &str| args.iter().skip_while(|a| *a != flag).nth(1).expect("missing flag").clone();
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(60));
        std::process::exit(0);
    });
    let port = after("--port");
    let server = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let note = std::path::Path::new(&after("-m")).with_file_name("port");
    let launch = format!("{} {}", after("--host"), std::env::var("LLAMA_API_KEY").unwrap());
    std::fs::write(note.with_file_name("launch"), launch).unwrap();
    std::fs::write(note, port).unwrap();
    for mut s in server.incoming().flatten() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].starts_with(b"GET /health") {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            } else if std::env::var_os("STAND_IN_REFUSES").is_some() {
                let _ = s.write_all(b"HTTP/1.1 401 No\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            } else {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        });
    }
}
