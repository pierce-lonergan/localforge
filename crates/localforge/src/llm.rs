//! Minimal client for an OpenAI-compatible chat endpoint.

use crate::stop::Stop;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

#[derive(Clone)]
pub struct Client {
    base: String,
    key: Option<String>,
    http: ureq::Agent,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub prompt_tokens: u64,
    /// Prompt tokens served from the KV cache.
    pub cached_tokens: u64,
    pub prompt_ms: f64,
    pub output_tokens: u64,
}

/// An answer from the server that is not a success.
#[derive(Debug)]
pub struct ServerError {
    pub status: u16,
    pub body: String,
}

impl ServerError {
    /// The prompt was longer than the context window.
    pub fn is_too_long(&self) -> bool {
        self.status == 400 && (self.body.contains("exceed_context_size") || self.body.contains("context size"))
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the model server returned {}: {}", self.status, self.body)
    }
}

impl std::error::Error for ServerError {}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Parsed arguments, or the parse error to show the model.
    pub args: std::result::Result<Value, String>,
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub content: String,
    pub calls: Vec<ToolCall>,
    /// Tool calls exactly as received, to send back in the next request.
    pub raw_calls: Option<Value>,
    pub truncated: bool,
    pub stats: Stats,
}

pub struct Request<'a> {
    pub model: &'a str,
    pub messages: &'a [Value],
    pub tools: &'a Value,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// A part of a reply that just arrived.
pub enum Piece<'a> {
    Text(&'a str),
    /// The model is thinking or writing a tool call.
    Hidden,
}

/// Bytes a streamed reply may always have. ureq has the same limit for one that is sent whole.
const MAX_REPLY: u64 = 10 << 20;

/// How long to wait for a whole reply. A big model on the CPU can take
/// many minutes to read the prompt and most of a second per token. A server that crashes
/// closes the connection, so this only bounds one that hangs.
fn reply_limit(max_tokens: u32) -> Duration {
    Duration::from_secs(30 * 60 + u64::from(max_tokens))
}

impl Client {
    pub fn new(base: &str, key: Option<String>, allow_remote: bool) -> Result<Self> {
        let base = base.trim_end_matches('/').trim_end_matches("/v1").to_owned();
        let host = base.strip_prefix("http://").context("the URL must start with http://")?;
        let host = host.split('/').next().unwrap_or_default();
        ensure!(!host.contains('@'), "put credentials in LOCALFORGE_API_KEY, not in the URL");
        let name = if host.starts_with('[') {
            host.split(']').next().unwrap_or_default().trim_start_matches('[')
        } else {
            host.split(':').next().unwrap_or_default()
        };
        let local = matches!(name, "127.0.0.1" | "localhost" | "::1");
        ensure!(
            allow_remote || local,
            "{name} is not this machine; pass --allow-remote to send your code there"
        );
        let mut http = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(900)))
            .http_status_as_error(false)
            .max_redirects(0);
        if local {
            // ureq follows HTTP_PROXY even for loopback, which would send the code away.
            http = http.proxy(None);
        }
        let http = http.build().into();
        Ok(Self { base, key, http })
    }

    pub fn healthy(&self) -> bool {
        self.http
            .get(format!("{}/health", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call()
            .is_ok_and(|r| r.status().is_success())
    }

    /// Check that the server knows our key without giving away which key is right. Another
    /// program that took the port can answer, but has to guess one request out of 32.
    pub fn server_knows_key(&self) -> Result<bool> {
        const DECOYS: u8 = 31;
        let Some(key) = &self.key else { return Ok(false) };
        let mut random = [0u8; 1 + DECOYS as usize * 24];
        getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
        let mut keys: Vec<String> = random[1..]
            .chunks(24)
            .map(|c| c.iter().map(|b| format!("{b:02x}")).collect())
            .collect();
        let at = (random[0] % (DECOYS + 1)) as usize;
        keys.insert(at, key.clone());
        for (i, k) in keys.iter().enumerate() {
            let res = self
                .http
                .post(format!("{}/v1/chat/completions", self.base))
                .header("Authorization", format!("Bearer {k}"))
                .send_json(json!({}))?;
            if (res.status() == 401) == (i == at) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Ask for a reply and report its pieces as they arrive. A server that does not stream
    /// sends it whole. Setting `stop` ends the request with the error `Stopped`.
    pub fn chat(&self, request: &Request, stop: &Stop, on_piece: &mut dyn FnMut(Piece)) -> Result<Reply> {
        // An agent for this request alone, because a stop closes all of its connections.
        let http = ureq::Agent::new_with_config(self.http.config().clone());
        stop.watch(Some(http.clone()));
        let reply = self.request(&http, request, on_piece);
        stop.watch(None);
        stop.check()?;
        reply
    }

    fn request(&self, http: &ureq::Agent, r: &Request, on_piece: &mut dyn FnMut(Piece)) -> Result<Reply> {
        let mut body = json!({
            "model": r.model, "messages": r.messages, "max_tokens": r.max_tokens,
            "temperature": r.temperature, "stream": true, "stream_options": {"include_usage": true},
        });
        if r.tools.as_array().is_some_and(|t| !t.is_empty()) {
            body["tools"] = r.tools.clone();
        }
        let post = |body: &Value| {
            let mut req = http
                .post(format!("{}/v1/chat/completions", self.base))
                .config()
                .timeout_global(Some(reply_limit(r.max_tokens)))
                .build();
            if let Some(k) = &self.key {
                req = req.header("Authorization", format!("Bearer {k}"));
            }
            req.send_json(body).context("the model server did not answer")
        };
        let mut res = post(&body)?;
        if res.status().is_success() && res.body().mime_type() == Some("text/event-stream") {
            // Each token comes with a few hundred bytes around it.
            let limit = MAX_REPLY + 1024 * u64::from(r.max_tokens);
            return read_stream(res.body_mut().with_config().limit(limit).reader(), on_piece);
        }
        let mut text = res.body_mut().read_to_string()?;
        // llama.cpp until May 2025 answers "Cannot use tools with stream".
        if !res.status().is_success() && ["with stream", "stream_options"].iter().any(|s| text.contains(s)) {
            body["stream"] = json!(false);
            body.as_object_mut().and_then(|b| b.remove("stream_options"));
            res = post(&body)?;
            text = res.body_mut().read_to_string()?;
        }
        let status = res.status();
        if !status.is_success() {
            bail!(ServerError { status: status.as_u16(), body: text.chars().take(600).collect() });
        }
        parse_reply(&serde_json::from_str(&text).context("the reply was not JSON")?)
    }
}

/// Read server-sent events up to the end of the reply.
fn read_stream(body: impl Read, on_piece: &mut dyn FnMut(Piece)) -> Result<Reply> {
    const BROKEN: &str = "the model server broke off in the middle of its reply";
    let (mut body, mut line, mut parts) = (BufReader::new(body), Vec::new(), Parts::default());
    loop {
        line.clear();
        if body.read_until(b'\n', &mut line).context(BROKEN)? == 0 {
            ensure!(!parts.finish.is_null(), BROKEN);
            break;
        }
        let text = String::from_utf8_lossy(&line);
        // llama.cpp before October 2025 reports an error in a field of its own.
        if let Some(e) = text.strip_prefix("error:").map(str::trim) {
            bail!(late_error(&serde_json::from_str(e).unwrap_or_else(|_| json!(e))));
        }
        match text.strip_prefix("data:").map(str::trim) {
            None | Some("") => {}
            Some("[DONE]") => break,
            Some(data) => parts.add(&serde_json::from_str(data).context("a part of the reply was not JSON")?, on_piece)?,
        }
    }
    parse_reply(&parts.whole())
}

/// An error in the middle of a stream. It is too late for a status line, so the server puts
/// the status in the text.
fn late_error(e: &Value) -> ServerError {
    let status = e["code"].as_u64().and_then(|c| u16::try_from(c).ok()).filter(|c| (400..600).contains(c));
    ServerError { status: status.unwrap_or(500), body: e.to_string().chars().take(600).collect() }
}

/// A streamed reply that is being put together.
#[derive(Default)]
struct Parts {
    content: String,
    calls: Vec<CallParts>,
    finish: Value,
    usage: Value,
    timings: Value,
}

struct CallParts {
    index: Option<u64>,
    id: String,
    name: String,
    args: String,
}

impl CallParts {
    /// Whether a piece that does not have the id of this call belongs to it all the same.
    fn goes_on(&self, id: &str, name: &str, args: &Value) -> bool {
        // The first piece of a call has the name. Some servers make up an id for every piece.
        if name.is_empty() {
            return true;
        }
        let other_id = !id.is_empty() && !self.id.is_empty();
        let other_name = !self.name.is_empty() && self.name != name;
        if other_id || other_name {
            return false;
        }
        // The braces are looked at first, because reading the arguments for each piece is slow.
        let starts = args.is_object() || args.as_str().is_some_and(|a| a.trim_start().starts_with('{'));
        let ended = || self.args.trim_end().ends_with('}') && serde_json::from_str::<Value>(&self.args).is_ok();
        !(starts && ended())
    }
}

impl Parts {
    fn add(&mut self, v: &Value, on_piece: &mut dyn FnMut(Piece)) -> Result<()> {
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            bail!(late_error(e));
        }
        // The counts come in the last parts, which may have no choices.
        let choice = &v["choices"][0];
        for (kept, new) in [(&mut self.usage, &v["usage"]), (&mut self.timings, &v["timings"]), (&mut self.finish, &choice["finish_reason"])] {
            if !new.is_null() && new != "" {
                *kept = new.clone();
            }
        }
        let text = |key: &str| choice["delta"][key].as_str().filter(|s| !s.is_empty());
        if let Some(s) = text("content") {
            self.content += s;
            on_piece(Piece::Text(s));
        }
        let calls = choice["delta"]["tool_calls"].as_array();
        // llama.cpp uses the first name, Ollama and newer versions of vLLM the second.
        let thinks = text("reasoning_content").or(text("reasoning")).is_some();
        if thinks || calls.is_some_and(|c| !c.is_empty()) {
            on_piece(Piece::Hidden);
        }
        calls.into_iter().flatten().try_for_each(|c| self.add_call(c))
    }

    fn add_call(&mut self, c: &Value) -> Result<()> {
        ensure!(c.is_object(), "the reply has a tool call that is not an object");
        let (index, id) = (c["index"].as_u64(), c["id"].as_str().unwrap_or_default());
        let (name, args) = (c["function"]["name"].as_str().unwrap_or_default(), &c["function"]["arguments"]);
        // Some servers leave out the index, or give every call the same one. Then the id tells
        // where a new call starts, or else the name and the arguments.
        let here = |old: &CallParts| index.is_none() || old.index == index;
        let same_id = self.calls.iter().rposition(|old| here(old) && !id.is_empty() && old.id == id);
        let same = same_id.or_else(|| self.calls.iter().rposition(|old| here(old) && old.goes_on(id, name, args)));
        let at = match same.and_then(|i| self.calls.get_mut(i)) {
            Some(old) => old,
            None => {
                ensure!(self.calls.len() < 256, "the reply has too many tool calls");
                self.calls.push(CallParts { index, id: String::new(), name: String::new(), args: String::new() });
                self.calls.last_mut().context("a call was just added")?
            }
        };
        if at.id.is_empty() {
            at.id = id.to_owned();
        }
        if at.name.is_empty() {
            at.name = name.to_owned();
        }
        match args {
            Value::Null => {}
            Value::String(s) => at.args += s,
            other => at.args = other.to_string(),
        }
        Ok(())
    }

    /// The reply as a server sends it in one piece.
    fn whole(self) -> Value {
        let calls: Vec<Value> = self
            .calls
            .into_iter()
            .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args}}))
            .collect();
        json!({
            "choices": [{"finish_reason": self.finish, "message": {"content": self.content, "tool_calls": calls}}],
            "usage": self.usage, "timings": self.timings,
        })
    }
}

fn parse_reply(v: &Value) -> Result<Reply> {
    let choice = v.pointer("/choices/0").context("the reply has no choices")?;
    let msg = &choice["message"];
    let raw_calls = msg["tool_calls"].as_array().filter(|a| !a.is_empty());
    ensure!(raw_calls.into_iter().flatten().all(Value::is_object), "the reply has a tool call that is not an object");
    let calls = raw_calls
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, c)| ToolCall {
            id: c["id"].as_str().filter(|s| !s.is_empty()).map_or(format!("call_{i}"), Into::into),
            name: c["function"]["name"].as_str().unwrap_or_default().to_owned(),
            args: match &c["function"]["arguments"] {
                Value::String(s) if s.trim().is_empty() => Ok(json!({})),
                Value::String(s) => serde_json::from_str(s)
                    .map_err(|e| format!("the arguments were not valid JSON: {e}")),
                Value::Null => Ok(json!({})),
                other => Ok(other.clone()),
            },
        })
        .collect();
    let t = &v["timings"];
    let usage = &v["usage"];
    let cached = t["cache_n"]
        .as_u64()
        .or_else(|| usage.pointer("/prompt_tokens_details/cached_tokens")?.as_u64())
        .unwrap_or(0);
    Ok(Reply {
        content: msg["content"].as_str().unwrap_or_default().to_owned(),
        calls,
        raw_calls: raw_calls.map(|a| Value::Array(a.clone())),
        truncated: choice["finish_reason"] == "length",
        stats: Stats {
            prompt_tokens: usage["prompt_tokens"]
                .as_u64()
                .unwrap_or_else(|| cached + t["prompt_n"].as_u64().unwrap_or(0)),
            cached_tokens: cached,
            prompt_ms: t["prompt_ms"].as_f64().unwrap_or(0.0),
            output_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fake_server, fake_stream, says};

    #[test]
    fn only_this_machine_unless_allowed() {
        for ok in ["http://127.0.0.1:8080/v1/", "http://localhost:1", "http://[::1]:9"] {
            assert!(Client::new(ok, None, false).is_ok(), "{ok}");
        }
        for bad in ["http://192.168.1.5:8080", "http://127.0.0.1.evil.com", "http://127.0.0.1@evil.com"] {
            assert!(Client::new(bad, None, false).is_err(), "{bad}");
        }
        assert!(Client::new("http://192.168.1.5:8080", None, true).is_ok());
    }

    #[test]
    fn reads_tool_calls_bad_arguments_and_cache_counts() {
        let r = parse_reply(&json!({
            "choices": [{"finish_reason": "tool_calls", "message": {"content": null, "tool_calls": [
                {"id": "a", "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"}},
                {"id": "", "function": {"name": "bad", "arguments": "{oops"}}]}}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 7},
            "timings": {"cache_n": 90, "prompt_n": 10, "prompt_ms": 5.5}
        }))
        .unwrap();
        assert_eq!(r.calls[0].args.as_ref().unwrap()["path"], "x");
        assert!(r.calls[1].args.is_err() && r.calls[1].id == "call_1");
        assert_eq!((r.stats.prompt_tokens, r.stats.cached_tokens), (100, 90));
        assert!(parse_reply(&json!({"error": "x"})).is_err());
        assert!(parse_reply(&json!({"choices": [{"message": {"tool_calls": ["oops"]}}]})).is_err());
    }

    #[test]
    fn a_reply_may_take_longer_than_other_requests() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = Client::new(&format!("http://{}", server.local_addr().unwrap()), None, false).unwrap();
        c.http = ureq::Agent::config_builder().timeout_global(Some(Duration::from_millis(300))).build().into();
        std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            // Takes in the whole request, then waits a second for more.
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            while s.read(&mut [0; 4096]).is_ok_and(|n| n > 0) {}
            let text = r#"{"choices": [{"message": {"content": "slow"}}]}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}", text.len());
        });
        assert_eq!(chat(&c, 1, &Stop::default()).0.unwrap().content, "slow");
    }

    /// The reply, and what was reported while it arrived. `None` stands for a hidden piece.
    fn chat(c: &Client, max_tokens: u32, stop: &Stop) -> (Result<Reply>, Vec<Option<String>>) {
        let mut seen = Vec::new();
        let request = Request { model: "m", messages: &[], tools: &Value::Null, max_tokens, temperature: 0.0 };
        let reply = c.chat(&request, stop, &mut |p| seen.push(if let Piece::Text(t) = p { Some(t.to_owned()) } else { None }));
        (reply, seen)
    }

    /// The same for a server that sends this body as a stream and then closes the connection.
    fn stream(body: &str) -> (Result<Reply>, Vec<Option<String>>) {
        chat(&fake_stream(vec![body.to_owned()]).0, 1, &Stop::default())
    }

    fn event(delta: Value) -> String {
        format!("data: {}\n\n", json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]}))
    }

    fn end(reason: &str) -> String {
        format!("data: {}\n\n", json!({"choices": [{"delta": {}, "finish_reason": reason}]}))
    }

    #[test]
    fn a_stream_is_reported_as_it_arrives_and_put_together() {
        let call = |c: Value| event(json!({"tool_calls": [c]}));
        let body = [
            ": a comment\r\n\r\nevent: message\n".into(),
            event(json!({"role": "assistant", "content": null})),
            event(json!({"reasoning_content": "hm"})),
            event(json!({"reasoning": "hm"})),
            event(json!({"content": "I will "})),
            event(json!({"content": "l\u{f6}ok"})).replace('\n', "\r\n"),
            call(json!({"index": 0, "id": "a", "type": "function", "function": {"name": "read_file", "arguments": "{\"pa"}})),
            call(json!({"index": 1, "id": "b", "function": {"name": "search", "arguments": "{}"}})),
            call(json!({"index": 0, "function": {"arguments": "th\": \"x\"}"}})),
            end("tool_calls"),
            "data: {\"choices\": [], \"usage\": {\"prompt_tokens\": 100, \"completion_tokens\": 7}, \"timings\": {\"cache_n\": 90, \"prompt_ms\": 5.5}}\n\n".into(),
            "data: [DONE]\n\ndata: not read any more\n".into(),
        ]
        .concat();
        let (reply, seen) = stream(&body);
        let r = reply.unwrap();
        assert_eq!(seen, [None, None, Some("I will ".into()), Some("l\u{f6}ok".into()), None, None, None]);
        assert_eq!((r.content.as_str(), r.calls.len(), r.truncated), ("I will l\u{f6}ok", 2, false));
        assert_eq!((r.calls[0].args.as_ref().unwrap(), r.calls[1].name.as_str()), (&json!({"path": "x"}), "search"));
        assert_eq!(r.raw_calls.unwrap()[0], json!({"id": "a", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\": \"x\"}"}}));
        assert_eq!((r.stats.prompt_tokens, r.stats.cached_tokens, r.stats.output_tokens, r.stats.prompt_ms), (100, 90, 7, 5.5));

        // The last line can be missing, but not the reason to end.
        assert!(stream(&(event(json!({"content": "a"})) + &end("length"))).0.unwrap().truncated);
        assert_eq!(stream("data: [DONE]").0.unwrap().content, "");
    }

    #[test]
    fn calls_are_told_apart_without_a_useful_index() {
        for index in [json!(0), json!(null)] {
            let call = |id: Value, args: Value| event(json!({"tool_calls": [{"index": index, "id": id, "function": {"name": "f", "arguments": args}}]}));
            let body = [
                call(json!("a"), json!("{\"x\":")), call(json!("a"), json!("1}")), call(json!("b"), json!({"x": 2})),
                call(json!("c"), json!("{\"x\"")), call(json!(null), json!(": 3}")), end("tool_calls"),
            ]
            .concat();
            let calls = stream(&body).0.unwrap().calls;
            assert_eq!(calls.iter().map(|c| c.args.as_ref().unwrap()["x"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3], "{index}");
            assert!(calls.iter().all(|c| c.name == "f"));
        }
    }

    /// Pieces as other servers send them: the index and id of a call, its name and arguments.
    #[test]
    fn calls_are_told_apart_by_their_names_as_well() {
        let piece = |(index, id, name, args): &(Value, Value, Value, &str)| json!({"index": index, "id": id, "function": {"name": name, "arguments": args}});
        let calls = |pieces: &[(Value, Value, Value, &str)], at_once: bool| {
            let pieces: Vec<Value> = pieces.iter().map(piece).collect();
            let events = if at_once { event(json!({"tool_calls": pieces})) } else { pieces.iter().map(|p| event(json!({"tool_calls": [p]}))).collect() };
            let calls = stream(&(events + &end("tool_calls"))).0.unwrap().calls;
            calls.iter().map(|c| format!("{} {}", c.name, c.args.as_ref().map_or("broken".into(), Value::to_string))).collect::<Vec<_>>()
        };
        let none = || Value::Null;
        for at_once in [true, false] {
            // Whole calls without an index or an id.
            assert_eq!(calls(&[(none(), none(), json!("f"), "{\"x\":1}"), (none(), none(), json!("g"), "{}")], at_once), ["f {\"x\":1}", "g {}"]);
            assert_eq!(calls(&[(json!(0), json!(""), json!("f"), "{\"x\":1}"), (json!(0), json!(""), json!("f"), "{\"x\":2}")], at_once), ["f {\"x\":1}", "f {\"x\":2}"]);
            // A new id with every piece, but the name only with the first.
            assert_eq!(calls(&[(json!(0), json!("a"), json!("f"), ""), (json!(0), json!("b"), none(), "{\"x\":"), (json!(0), json!("c"), none(), "1}")], at_once), ["f {\"x\":1}"]);
            // Text that looks like the end of one call and the start of another.
            assert_eq!(calls(&[(json!(0), none(), json!("f"), "{\"x\":\"}"), (json!(0), none(), json!("f"), "{\"}")], at_once), ["f {\"x\":\"}{\"}"]);
        }
    }

    #[test]
    fn a_broken_stream_is_an_error() {
        let text = event(json!({"content": "half"}));
        for (body, want) in [
            (String::new(), "broke off"),
            (text.clone(), "broke off"),
            // Some servers write an empty reason until there is one.
            (text.replace("null", "\"\""), "broke off"),
            (format!("{text}data: {{\"choices\": [{{\"del"), "not JSON"),
            (event(json!({"tool_calls": ["oops"]})), "not an object"),
            ((0..300).map(|i| event(json!({"tool_calls": [{"index": i}]}))).collect(), "too many"),
            // Larger than the server may send, on one line or many.
            (format!("data: \"{}", "x".repeat(11 << 20)), "limit"),
            (event(json!({"content": "x".repeat(1 << 20)})).repeat(11), "limit"),
        ] {
            let err = format!("{:#}", stream(&body).0.unwrap_err());
            assert!(err.contains(want), "{err}");
        }
        let failed = |e: Value| {
            let err = stream(&format!("{text}data: {}\n\n", json!({"error": e}))).0.unwrap_err();
            let e = err.downcast_ref::<ServerError>().unwrap();
            (e.status, e.is_too_long())
        };
        assert_eq!(failed(json!({"code": 500, "message": "cannot parse"})), (500, false));
        assert_eq!(failed(json!({"code": 400, "type": "exceed_context_size_error"})), (400, true));
        assert_eq!(failed(json!("odd")), (500, false));
        // The form of llama.cpp before October 2025.
        let old = |rest: &str| stream(&format!("{text}error: {rest}\n\n")).0.unwrap_err();
        let err = old("{\"code\": 400, \"type\": \"exceed_context_size_error\"}");
        assert!(err.downcast_ref::<ServerError>().unwrap().is_too_long(), "{err:#}");
        assert_eq!(old("odd").downcast_ref::<ServerError>().unwrap().status, 500);
    }

    #[test]
    fn a_server_that_cannot_stream_is_asked_for_a_whole_reply() {
        let failed = |text: &str| json!({"status": 500, "error": {"code": 500, "message": text, "type": "server_error"}});
        let refused = failed("Cannot use tools with stream");
        let (client, reqs) = fake_server(vec![refused.clone(), says("ok"), refused, failed("busy"), failed("busy")]);
        assert_eq!(chat(&client, 1, &Stop::default()).0.unwrap().content, "ok");
        let req = reqs.lock().unwrap()[1].clone();
        assert!(req["stream"] == false && req.get("stream_options").is_none(), "{req}");
        for _ in 0..2 {
            assert!(chat(&client, 1, &Stop::default()).0.unwrap_err().to_string().contains("busy"));
        }
        assert_eq!(reqs.lock().unwrap().len(), 5, "other errors are not asked about twice");
    }

    #[test]
    fn a_stop_closes_the_connection_at_once() {
        use std::io::Write;
        // The server is still reading the prompt, or in the middle of its reply.
        for start in ["", "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\": [{\"delta\": {\"content\": \"a\"}}]}\n\n"] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let c = Client::new(&format!("http://{}", server.local_addr().unwrap()), None, false).unwrap();
            let stop = Stop::default();
            let flag = stop.clone();
            let server = std::thread::spawn(move || {
                let (mut s, _) = server.accept().unwrap();
                s.write_all(start.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                flag.set();
                // Reads the request and then the end of the connection. It would fail after 10 s.
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut buf = [0; 4096];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) => return true,
                        Ok(_) => {}
                        Err(e) => return e.kind() == std::io::ErrorKind::ConnectionReset || e.kind() == std::io::ErrorKind::ConnectionAborted,
                    }
                }
            });
            let begin = std::time::Instant::now();
            let (reply, seen) = chat(&c, 1, &stop);
            assert!(reply.unwrap_err().is::<crate::stop::Stopped>());
            assert!(begin.elapsed() < Duration::from_secs(5));
            assert_eq!(seen.len(), usize::from(!start.is_empty()));
            assert!(server.join().unwrap(), "the connection is still open");
            // A flag that is already set ends the next request as well.
            assert!(chat(&c, 1, &stop).0.unwrap_err().is::<crate::stop::Stopped>());
        }
    }

    /// The check runs in a child process, because proxies are read from the environment.
    #[test]
    fn a_proxy_setting_is_ignored_for_this_machine() {
        use std::io::{Read, Write};
        if let Ok(url) = std::env::var("LOCALFORGE_TEST_URL") {
            assert!(Client::new(&url, None, false).unwrap().healthy(), "the request went to the proxy");
            return;
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let _ = s.read(&mut [0; 4096]);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "llm::tests::a_proxy_setting_is_ignored_for_this_machine"])
            .env("LOCALFORGE_TEST_URL", url)
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
