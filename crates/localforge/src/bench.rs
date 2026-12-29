//! Measures KV cache reuse on a real server by replaying a scripted agent session.
//!
//! The script is the same for every strategy, so differences come from how the prompt is
//! managed. It measures tokens and time. It does not measure whether answers get better.

use crate::agent::render;
use crate::llm::{Client, Request, Stats};
use crate::stop::Stop;
use anyhow::{Result, ensure};
use localforge_memory::context::{Message, Role, Strategy, SweepPolicy, WorkingContext};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub strategy: &'static str,
    pub steps: usize,
    pub prompt_tokens: u64,
    pub processed_tokens: u64,
    pub hit_rate: f64,
    pub prefill_seconds: f64,
    pub peak_prompt: u64,
    pub sweeps: usize,
}

const CASES: &[(&str, Strategy, bool)] = &[
    ("append only", Strategy::Append, false),
    ("LazySweep", Strategy::LazySweep, false),
    ("fold every step", Strategy::EveryStep, false),
    ("append, changing system prompt", Strategy::Append, true),
];

pub fn run(client: &Client, model: &str, n_ctx: usize, steps: usize, mut progress: impl FnMut(&Row)) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    // The first request pays for GPU start-up, so make one that is not counted.
    let warm_up = json!({"role": "user", "content": "Warm-up text for the server. ".repeat(400)});
    let first = ask(client, model, &[warm_up])?;
    // Zero tokens out of zero would look like a perfect hit rate.
    ensure!(first.prompt_tokens > 0, "this server does not report token counts, so there is nothing to measure");
    for (i, &(name, strategy, volatile)) in CASES.iter().enumerate() {
        let policy = SweepPolicy { strategy, ..SweepPolicy::for_window(n_ctx) };
        // A different first line per case, so no case can reuse another's cache.
        let system = |step: usize| {
            let note = if volatile { format!("\nCurrent step: {step}") } else { String::new() };
            format!("Benchmark case {i} of {}.{note}\n{}", CASES.len(), "You are a coding agent. ".repeat(250))
        };
        let mut ctx = WorkingContext::new(1700, policy);
        ctx.push(Message::new(1, Role::User, "Read the modules one by one."));
        let mut row = Row {
            strategy: name, steps, prompt_tokens: 0, processed_tokens: 0, hit_rate: 0.0,
            prefill_seconds: 0.0, peak_prompt: 0, sweeps: 0,
        };
        for step in 0..steps {
            row.sweeps += ctx.maybe_sweep().is_some() as usize;
            let r = ask(client, model, &render(&system(step), &ctx))?;
            row.prompt_tokens += r.prompt_tokens;
            row.processed_tokens += r.prompt_tokens.saturating_sub(r.cached_tokens);
            row.prefill_seconds += r.prompt_ms / 1000.0;
            row.peak_prompt = row.peak_prompt.max(r.prompt_tokens);
            script_step(&mut ctx, step);
        }
        row.hit_rate = 1.0 - row.processed_tokens as f64 / row.prompt_tokens.max(1) as f64;
        progress(&row);
        rows.push(row);
    }
    Ok(rows)
}

/// Have the server read a prompt and write one token.
fn ask(client: &Client, model: &str, messages: &[Value]) -> Result<Stats> {
    let request = Request { model, messages, tools: &Value::Null, max_tokens: 1, temperature: 0.0 };
    Ok(client.chat(&request, &Stop::default(), &mut |_| {})?.stats)
}

/// One scripted step: the model asks for a file and gets about 900 tokens of code.
fn script_step(ctx: &mut WorkingContext, step: usize) {
    let path = format!("src/module_{step}.rs");
    let turn = 2 + step as i64 * 2;
    let id = format!("call_{step}");
    let mut ask = Message::new(turn, Role::Assistant, "");
    ask.tool_calls = Some(json!([{"id": id, "type": "function", "function": {
        "name": "read_file", "arguments": json!({"path": path}).to_string()}}]));
    ctx.push(ask);
    let code: String = (0..42)
        .map(|l| format!("pub fn handler_{step}_{l}(input: &Request) -> Result<Response> {{ route(input, {}) }}\n", l * 7 + step))
        .collect();
    let mut out = Message::new(turn + 1, Role::Tool, code);
    out.tool = Some("read_file".into());
    out.target = Some(path);
    out.tool_call_id = Some(id);
    ctx.push(out);
}

pub fn table(rows: &[Row]) -> String {
    let mut s = String::from(
        "| Strategy | Prompt tokens | Processed | Cache hit rate | Prefill time | Peak prompt | Sweeps |\n\
         | :--- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for r in rows {
        s += &format!(
            "| {} | {} | {} | {:.1}% | {:.2} s | {} | {} |\n",
            r.strategy, r.prompt_tokens, r.processed_tokens, r.hit_rate * 100.0,
            r.prefill_seconds, r.peak_prompt, r.sweeps
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fake_server, says};

    #[test]
    fn a_server_without_token_counts_does_not_get_a_perfect_score() {
        let silent = json!({"choices": [{"message": {"content": "ok"}}]});
        let bench = |reply: Value| run(&fake_server(vec![reply; 5]).0, "m", 32_768, 1, |_| {});
        let err = bench(silent).unwrap_err().to_string();
        assert!(err.contains("token counts"), "{err}");
        assert!(bench(says("ok")).unwrap().iter().all(|r| r.prompt_tokens == 500 && r.hit_rate == 0.0));
    }
}
