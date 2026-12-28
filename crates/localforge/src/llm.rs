//! Minimal client for an OpenAI-compatible chat endpoint.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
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

/// How long to wait for a reply, which arrives in one piece. A big model on the CPU can take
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

    pub fn chat(&self, model: &str, messages: &[Value], tools: &Value, max_tokens: u32, temperature: f32) -> Result<Reply> {
        let mut body = json!({
            "model": model, "messages": messages, "max_tokens": max_tokens,
            "temperature": temperature, "stream": false,
        });
        if tools.as_array().is_some_and(|t| !t.is_empty()) {
            body["tools"] = tools.clone();
        }
        let mut req = self
            .http
            .post(format!("{}/v1/chat/completions", self.base))
            .config()
            .timeout_global(Some(reply_limit(max_tokens)))
            .build();
        if let Some(k) = &self.key {
            req = req.header("Authorization", format!("Bearer {k}"));
        }
        let mut res = req.send_json(&body).context("the model server did not answer")?;
        let status = res.status();
        let text = res.body_mut().read_to_string()?;
        if !status.is_success() {
            bail!(ServerError { status: status.as_u16(), body: text.chars().take(600).collect() });
        }
        parse_reply(&serde_json::from_str(&text).context("the reply was not JSON")?)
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
        assert_eq!(c.chat("m", &[], &Value::Null, 1, 0.0).unwrap().content, "slow");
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
            .env("LOCALFORGE_TEST_URL", &url)
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
}
