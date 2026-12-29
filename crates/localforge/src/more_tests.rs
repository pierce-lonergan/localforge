//! Each test pins a rule that the unit tests do not cover.

use crate::agent::tests::{calls, fake_server, run, run_in, says};
use crate::gguf::{Gguf, Meta};
use crate::llm::{Client, Request};
use crate::plan::{Plan, Shape};
use crate::stop::Stop;
use crate::tools::Tools;
use localforge_memory::embed::HashEmbedder;
use localforge_memory::store::Store;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

fn tools(dir: &Path) -> Tools {
    Tools::new(dir, Box::new(|_| true)).unwrap()
}

fn store() -> Store {
    Store::in_memory(&HashEmbedder::new(256)).unwrap()
}

#[test]
fn links_out_of_the_workspace_are_refused() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(other.path().join("secret.txt"), "s").unwrap();
    let link = dir.path().join("link");
    let mut make = if cfg!(windows) { Command::new("cmd") } else { Command::new("ln") };
    if cfg!(windows) {
        make.args(["/C", "mklink", "/J"]).arg(&link).arg(other.path());
    } else {
        make.arg("-s").arg(other.path()).arg(&link);
    }
    assert!(make.output().unwrap().status.success() && link.join("secret.txt").exists());
    let mut t = tools(dir.path());
    assert!(t.run("read_file", &json!({"path": "link/secret.txt"})).unwrap().is_err());
    assert!(t.run("edit_file", &json!({"path": "link/new.txt", "search": "", "replace": "x"})).unwrap().is_err());
}

#[test]
fn a_link_does_not_skip_the_approval() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("web")).unwrap();
    for (folder, link, to) in [("", ".vscode", "editor"), ("", ".cargo", "conf"), ("web", ".husky", "hooks")] {
        let (link, to) = (dir.path().join(folder).join(link), dir.path().join(to));
        std::fs::create_dir(&to).unwrap();
        let mut make = if cfg!(windows) { Command::new("cmd") } else { Command::new("ln") };
        if cfg!(windows) {
            make.args(["/C", "mklink", "/J"]).arg(&link).arg(&to);
        } else {
            make.arg("-s").arg(&to).arg(&link);
        }
        assert!(make.output().unwrap().status.success() && link.exists());
    }
    let mut t = Tools::new(dir.path(), Box::new(|_| false)).unwrap();
    let mut create = |path: &str| t.run("edit_file", &json!({"path": path, "search": "", "replace": "x"})).unwrap();
    for path in [".vscode/tasks.json", "editor/launch.json", ".cargo/config.toml", "conf/new/config.toml", "web/.husky/pre-commit", "hooks/pre-commit"] {
        assert!(create(path).is_err(), "wrote {path} without approval");
    }
    assert!(create("config/a.toml").is_ok() && create("editors.txt").is_ok());
}

/// Runs itself again with a secret set, because changing this process's environment is unsafe.
#[test]
fn commands_do_not_see_secrets() {
    if std::env::var_os("LF_TEST_TOKEN").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["commands_do_not_see_secrets", "--nocapture"])
            .envs([("LF_TEST_TOKEN", "hidden"), ("LF_TEST_PLAIN", "shown")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let show = if cfg!(windows) { "$env:LF_TEST_PLAIN; $env:LF_TEST_TOKEN" } else { "echo $LF_TEST_PLAIN $LF_TEST_TOKEN" };
    let out = tools(dir.path()).run("run_command", &json!({"command": show})).unwrap().unwrap();
    assert!(out.contains("shown") && !out.contains("hidden"), "{out}");
}

#[test]
fn urls_with_userinfo_are_refused_even_with_a_port() {
    assert!(Client::new("http://127.0.0.1:80@evil.example", None, false).is_err());
}

/// Answers one request and returns what was sent.
fn answer_once(listener: TcpListener, status_and_headers: String, body: &'static str) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let (mut got, mut buf) = (String::new(), [0u8; 4096]);
        while !got.ends_with('}') {
            let n = s.read(&mut buf).unwrap();
            if n == 0 { break; }
            got += &String::from_utf8_lossy(&buf[..n]);
        }
        write!(s, "HTTP/1.1 {status_and_headers}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        got.to_lowercase()
    })
}

#[test]
fn the_key_is_sent_and_redirects_are_not_followed() {
    let (server, other) = (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
    let (from, to) = (server.local_addr().unwrap(), other.local_addr().unwrap());
    answer_once(other, "200 OK".into(), r#"{"choices": [{"message": {"content": "x"}}]}"#);
    let sent = answer_once(server, format!("307 Temporary Redirect\r\nLocation: http://{to}/v1/chat/completions"), "");
    let c = Client::new(&format!("http://{from}"), Some("k123".into()), false).unwrap();
    let request = Request { model: "m", messages: &[], tools: &Value::Null, max_tokens: 1, temperature: 0.0 };
    let err = c.chat(&request, &Stop::default(), &mut |_| {}).unwrap_err().to_string();
    assert!(err.contains("307"), "{err}");
    assert!(sent.join().unwrap().contains("authorization: bearer k123"));
}

#[test]
fn saved_notes_are_agent_inferred_and_recall_does_not_repeat_itself() {
    // Notes are shown as quoted strings, so the last three do not look like their text.
    for note in ["greeting text says goodbye", "greeting \"x\" says goodbye", r"greeting in src\bye.txt says goodbye", "greeting\nsays goodbye"] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store();
        let ask = calls("memory_recall", json!({"query": "greeting goodbye"}));
        run(vec![calls("memory_save", json!({"content": note, "kind": "fact"})), says("ok")], dir.path(), &mut s, 5).0.unwrap();
        let (_, reqs) = run(vec![ask, says("ok")], dir.path(), &mut s, 5);
        let m = &reqs[1]["messages"];
        let first = m[1]["content"].as_str().unwrap();
        assert!(first.contains("goodbye\"") && first.contains("AgentInferred"), "{first}");
        assert_eq!(m[3]["content"], "[nothing new in memory]", "{note}");
    }
}

#[test]
fn the_guard_starts_at_the_third_repeat_and_bad_json_is_repaired() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
    let read = calls("read_file", json!({"path": "a.txt"}));
    let mut bad = read.clone();
    bad["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] = json!("{oops");
    let (_, reqs) = run(vec![read.clone(), read.clone(), read, bad, says("ok")], dir.path(), &mut store(), 9);
    let m = &reqs[4]["messages"];
    let text = |i: usize| m[i]["content"].as_str().unwrap();
    assert!(text(3).contains("hello") && text(5).contains("hello") && text(7).contains("twice in a row"));
    assert_eq!(m[8]["tool_calls"][0]["function"]["arguments"], "{}");
    assert!(text(9).contains("not valid JSON"));
}

#[test]
fn arguments_go_back_as_a_json_object() {
    let dir = tempfile::tempdir().unwrap();
    let good = json!("{\"path\": \"a\"}");
    for args in [json!(""), json!(" "), json!("null"), json!("[]"), json!(null), json!([]), json!({}), good.clone()] {
        let mut call = calls("list_files", json!({}));
        call["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] = args.clone();
        let (out, reqs) = run(vec![call, says("ok")], dir.path(), &mut store(), 5);
        assert_eq!(out.unwrap().answer, "ok");
        let sent = &reqs[1]["messages"][2]["tool_calls"][0]["function"]["arguments"];
        let kept = args == good || args.is_object();
        assert_eq!(*sent, if kept { args } else { json!("{}") });
    }
    // A call without a function to repair is still only an unknown tool.
    let mut call = calls("list_files", json!({}));
    call["choices"][0]["message"]["tool_calls"][0]["function"] = json!("oops");
    run(vec![call, says("ok")], dir.path(), &mut store(), 5).0.unwrap();
}

#[test]
fn a_prompt_that_cannot_fit_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "x".repeat(60_000)).unwrap();
    let (out, reqs) = run_in(8192, vec![says("ok")], dir.path(), &mut store(), 5);
    assert!(out.is_err_and(|e| e.to_string().contains("no longer fits")) && reqs.is_empty());
}

#[test]
fn many_outputs_in_one_step_share_a_quarter_of_the_window() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big.txt"), "some words on a line\n".repeat(2000)).unwrap();
    let mut many = calls("read_file", json!({"path": "big.txt"}));
    let one = many["choices"][0]["message"]["tool_calls"][0].clone();
    let list: Vec<Value> = (0..12)
        .map(|i| {
            let mut c = one.clone();
            c["function"]["arguments"] = json!(json!({"path": "big.txt", "start": i * 20 + 1}).to_string());
            c["id"] = json!(format!("c{i}"));
            c
        })
        .collect();
    many["choices"][0]["message"]["tool_calls"] = json!(list);
    let (out, reqs) = run(vec![many, says("ok")], dir.path(), &mut store(), 5);
    out.unwrap();
    let shown: Vec<&str> = reqs[1]["messages"].as_array().unwrap()[3..].iter().map(|m| m["content"].as_str().unwrap()).collect();
    assert_eq!(shown.len(), 12);
    assert!(!shown[0].contains("left out") && shown.iter().all(|s| s.starts_with("[big.txt lines")));
    let total: usize = shown.iter().map(|s| localforge_memory::estimate_tokens(s)).sum();
    assert!(total < 32_768 / 4 + 12 * 220, "{total}");
}

#[test]
fn restored_text_is_never_cut_by_other_calls_in_the_step() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..6 {
        std::fs::write(dir.path().join(format!("m{i}.rs")), format!("let v{i} = {i};\n").repeat(270)).unwrap();
    }
    let step = |list: Vec<(&str, Value)>| {
        let mut reply = calls("", json!({}));
        let list = list.iter().enumerate().map(|(i, (name, args))| {
            json!({"id": format!("c{i}"), "type": "function", "function": {"name": name, "arguments": args.to_string()}})
        });
        reply["choices"][0]["message"]["tool_calls"] = list.collect();
        reply
    };
    let read = |i: usize| ("read_file", json!({"path": format!("m{i}.rs")}));
    let restore = |turn: usize| ("restore_turn", json!({"turn": turn}));
    let mut replies: Vec<Value> = (0..4).map(|i| step(vec![read(i)])).collect();
    replies.push(step([3, 5, 7, 9].map(restore).into()));
    replies.push(step(vec![read(4), read(5), restore(3)]));
    replies.push(says("ok"));
    let (_, reqs) = run_in(8192, replies, dir.path(), &mut store(), 9);
    let m = reqs.last().unwrap()["messages"].as_array().unwrap();
    // All four are still in view, so the step adds four short pointers.
    assert!(m[11..15].iter().all(|m| m["content"].as_str().unwrap().starts_with("[SAME AS turn=")), "{:?}", &m[11..15]);
    // Two files leave too little room for a third text of that size.
    assert!(m[18]["content"].as_str().unwrap().contains("call restore_turn(3) again on its own"), "{}", m[18]);
}

fn toy(extra: &[(&str, Meta)]) -> Gguf {
    let mut meta: std::collections::BTreeMap<String, Meta> = [
        ("block_count", 4), ("embedding_length", 64), ("attention.head_count", 8),
        ("attention.head_count_kv", 2), ("attention.key_length", 16), ("attention.value_length", 48), ("context_length", 4096),
    ]
    .map(|(k, v)| (format!("toy.{k}"), Meta::Int(v)))
    .into();
    meta.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
    Gguf { arch: "toy".into(), meta, block_bytes: vec![1 << 30, 2 << 30, 3 << 30, 4 << 30], head_bytes: 0, tied: true, other_bytes: 1 << 20 }
}

#[test]
fn shape_from_header_counts_keys_values_and_checkpoints() {
    let s = Shape::from_gguf(&toy(&[])).unwrap();
    // 2 heads of 16 + 48 values, at 34 bytes for every 32.
    assert_eq!(s.kv_per_token, vec![136.0; 4]);
    assert!(!s.needs_checkpoints);
    assert_eq!(Plan::new(&s, 0, 32_768).ctx, 4096);
    for (k, v) in [("toy.attention.sliding_window", Meta::Int(9)), ("toy.ssm.state_size", Meta::Int(1)), ("toy.attention.recurrent_layers", Meta::Other)] {
        assert!(Shape::from_gguf(&toy(&[(k, v)])).unwrap().needs_checkpoints, "{k}");
    }
}

#[test]
fn plan_leaves_headroom_and_fills_from_the_last_layer() {
    let mut s = Shape::from_gguf(&toy(&[])).unwrap();
    s.kv_per_token = vec![0.0; 4];
    s.other_bytes = 0;
    let fixed = (700 + 512) << 20;
    // 7 GiB holds the last two blocks. One byte less holds only the last one.
    let cpu = |free| Plan::new(&s, free, 4096).cpu_weights >> 30;
    assert_eq!((cpu(fixed + (7 << 30)), cpu(fixed + (7 << 30) - 1)), (3, 6));
    let args = Plan::new(&s, 0, 4096).args().join(" ");
    assert!(["-fit off", "-ctk q8_0", "-ctv q8_0"].iter().all(|f| args.contains(f)), "{args}");
}

#[test]
fn an_output_head_on_the_gpu_is_not_counted_on_the_cpu() {
    let mut g = toy(&[]);
    // 3 GiB of embeddings. A head of its own adds 2 GiB, or else they are used twice.
    for (tied, other, head) in [(false, 5, 2), (true, 3, 3)] {
        (g.tied, g.other_bytes, g.head_bytes) = (tied, other << 30, head << 30);
        let cpu = |free| Plan::new(&Shape::from_gguf(&g).unwrap(), free, 4096).cpu_weights >> 30;
        assert_eq!((cpu(64 << 30), cpu(0)), (3, 10 + other), "tied: {tied}");
    }
}

#[test]
fn split_model_files_are_refused() {
    let mut b = b"GGUF\x03\0\0\0".to_vec();
    b.extend([0u64, 2].iter().flat_map(|n| n.to_le_bytes()));
    let mut text = |s: &str, tail: &[u8]| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
        b.extend(tail);
    };
    text("general.architecture", &8u32.to_le_bytes());
    text("toy", &[]);
    text("split.count", &[4, 0, 0, 0, 2, 0, 0, 0]);
    b.resize(256, 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m-00001-of-00002.gguf");
    std::fs::write(&path, b).unwrap();
    let err = format!("{:#}", Gguf::open(&path).unwrap_err());
    assert!(err.contains("split"), "{err}");
}

#[test]
fn listings_skip_build_folders_and_reads_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("target")).unwrap();
    std::fs::write(dir.path().join("target/o.txt"), "x").unwrap();
    std::fs::write(dir.path().join("a.txt"), "x\n".repeat(400)).unwrap();
    let mut t = tools(dir.path());
    assert_eq!(t.run("list_files", &json!({})).unwrap().unwrap(), "a.txt");
    assert_eq!(t.run("search", &json!({"text": "x"})).unwrap().unwrap().matches("target").count(), 0);
    let r = t.run("read_file", &json!({"path": "a.txt", "start": 11})).unwrap().unwrap();
    assert!(r.starts_with("[a.txt lines 11-310 of 400]"));
}

#[test]
fn a_search_without_matches_says_what_it_skipped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/target")).unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join("src/a.txt"), "x").unwrap();
    let mut t = tools(dir.path());
    let mut find = |path: &str| t.run("search", &json!({"text": "word", "path": path})).unwrap().unwrap();
    assert_eq!(find("src/a.txt"), "[no matches]");
    std::fs::write(dir.path().join("src/target/x86.rs"), "word").unwrap();
    std::fs::write(dir.path().join("src/latin1.txt"), b"word caf\xe9").unwrap();
    let all = find(".");
    assert!(all.starts_with("[no matches") && all.contains("src/target") && all.contains("1 file") && !all.contains(".git"), "{all}");
    assert!(find("src/latin1.txt").contains("1 file"), "a file named by the model could not be read");
}

#[test]
fn bench_reports_the_share_served_from_cache() {
    let mut reply = says("x");
    reply["usage"] = json!({"prompt_tokens": 100, "prompt_tokens_details": {"cached_tokens": 75}});
    let (client, _) = fake_server(vec![reply; 5]);
    let rows = crate::bench::run(&client, "m", 8192, 1, |_| {}).unwrap();
    assert!(rows.len() == 4 && rows.iter().all(|r| r.hit_rate == 0.75 && r.processed_tokens == 25));
}

#[test]
fn restoring_twice_pins_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let code = |i: usize| format!("// {i}\n{}", "let value = compute(input);\n".repeat(280));
    for i in 0..13 {
        std::fs::write(dir.path().join(format!("f{i}.rs")), code(i)).unwrap();
    }
    let read = |i: usize| calls("read_file", json!({"path": format!("f{i}.rs")}));
    let restore = calls("restore_turn", json!({"turn": 3}));
    let mut replies: Vec<Value> = (0..13).map(read).collect();
    let part = calls("read_file", json!({"path": "f0.rs", "start": 2}));
    replies.extend([restore.clone(), read(1), restore, part]);
    replies.extend((1..13).map(read));
    replies.push(says("ok"));
    let (out, reqs) = run(replies, dir.path(), &mut store(), 60);
    assert!(out.unwrap().totals.sweeps >= 2);
    let last = reqs.last().unwrap()["messages"].to_string();
    assert!(last.contains("[f0.rs lines 2-281 of 281]"));
}
