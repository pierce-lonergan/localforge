//! Tier 1: the working context.
//!
//! Messages are only appended. Old tool output is marked as foldable without touching the
//! prompt, then folded in one batch when keeping it has cost about as much as rebuilding
//! the cache would and there is enough of it. This is a heuristic with no proven bound.
//! Folding is reversible, because the original text is kept.

use crate::estimate_tokens;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Message {
    /// Id of this message in the ledger, used by `restore_turn`.
    pub turn: i64,
    pub role: Role,
    pub content: String,
    pub tool: Option<String>,
    /// What the tool acted on, for example a file path.
    pub target: Option<String>,
    pub is_error: bool,
    pub tool_calls: Option<Value>,
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn new(turn: i64, role: Role, content: impl Into<String>) -> Self {
        Self {
            turn,
            role,
            content: content.into(),
            tool: None,
            target: None,
            is_error: false,
            tool_calls: None,
            tool_call_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Never fold.
    Append,
    /// Fold everything old on every step. Kept as a benchmark baseline.
    EveryStep,
    /// Fold in batches when the accumulated cost justifies it.
    LazySweep,
}

#[derive(Debug, Clone)]
pub struct SweepPolicy {
    pub strategy: Strategy,
    /// Cost of carrying one dead token for one step, relative to prefilling one token.
    /// Like the limits below, a starting value that has not been calibrated.
    pub rho: f64,
    pub min_dead_for_rent: usize,
    pub min_dead_for_pressure: usize,
    /// Tool output from this many recent steps is never folded.
    pub recent_steps: usize,
    /// Context size where quality is expected to drop, whatever the window allows.
    pub watermark: usize,
    /// Smaller messages are not worth a stub.
    pub min_fold_tokens: usize,
}

impl SweepPolicy {
    pub fn for_window(n_ctx: usize) -> Self {
        Self {
            strategy: Strategy::LazySweep,
            rho: 0.08,
            min_dead_for_rent: 6000,
            min_dead_for_pressure: 4000,
            recent_steps: 6,
            watermark: (n_ctx * 3 / 4).min(32_768),
            min_fold_tokens: 150,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepReason {
    Rent,
    Pressure,
    Baseline,
    Emergency,
}

#[derive(Debug, Clone)]
pub struct SweepReport {
    pub reason: SweepReason,
    pub folded: Vec<i64>,
    pub tokens_removed: usize,
    /// Tokens after the first change, which the server has to process again.
    pub tokens_to_reprocess: usize,
}

#[derive(Debug, Clone)]
struct Entry {
    msg: Message,
    step: usize,
    tokens: usize,
    hash: blake3::Hash,
    /// Already a stub, or a pointer to an identical earlier message.
    folded: bool,
    /// The text before folding. The ledger only has a copy with secrets removed.
    original: Option<String>,
}

#[derive(Debug)]
pub struct WorkingContext {
    policy: SweepPolicy,
    prefix_tokens: usize,
    entries: Vec<Entry>,
    step: usize,
    rent: f64,
    restores: HashMap<(String, String), u32>,
    limit: usize,
    force: bool,
}

/// After this many restores of one tool and target, its newest output is folded only as a
/// last resort.
const RESTORE_LIMIT: u32 = 2;

/// Errors up to this size stay in view until space runs out. Longer ones are mostly build
/// and test logs, which are treated like other output.
const LONG_ERROR: usize = 1000;

impl WorkingContext {
    pub fn new(prefix_tokens: usize, policy: SweepPolicy) -> Self {
        Self {
            policy,
            prefix_tokens,
            entries: Vec::new(),
            step: 0,
            rent: 0.0,
            restores: HashMap::new(),
            limit: usize::MAX,
            force: false,
        }
    }

    /// Append a message. An exact repeat of tool output that is still visible becomes a
    /// short pointer, which costs nothing in cache terms because it is new text.
    pub fn push(&mut self, mut msg: Message) {
        if msg.role == Role::Assistant {
            self.step += 1;
        }
        let hash = blake3::hash(msg.content.as_bytes());
        let (mut folded, mut original) = (false, None);
        if msg.role == Role::Tool && estimate_tokens(&msg.content) >= self.policy.min_fold_tokens {
            let twin = self.entries.iter().position(|e| {
                !e.folded && e.msg.role == Role::Tool && e.hash == hash && !self.is_dead(e)
            });
            if let Some(i) = twin {
                // The text was just asked for again, so it is as recent as this step.
                self.entries[i].step = self.step;
                let turn = self.entries[i].msg.turn;
                let pointer = format!(
                    "[SAME AS turn={turn} -> identical output is above. If it has been folded since, call restore_turn({turn})]"
                );
                original = Some(std::mem::replace(&mut msg.content, pointer));
                folded = true;
            }
        }
        let tokens = message_tokens(&msg);
        self.entries.push(Entry { msg, step: self.step, tokens, hash, folded, original });
    }

    pub fn tokens(&self) -> usize {
        self.prefix_tokens + self.entries.iter().map(|e| e.tokens).sum::<usize>()
    }

    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.entries.iter().map(|e| &e.msg)
    }

    /// Tokens a sweep would remove right now.
    pub fn dead_tokens(&self) -> usize {
        self.entries.iter().filter(|e| self.is_dead(e)).map(|e| e.tokens).sum()
    }

    /// Call once per step, before the request is sent.
    pub fn maybe_sweep(&mut self) -> Option<SweepReport> {
        let dead = self.dead_tokens();
        if dead == 0 {
            return None;
        }
        match self.policy.strategy {
            Strategy::Append => None,
            Strategy::EveryStep => self.sweep(SweepReason::Baseline, self.policy.recent_steps),
            Strategy::LazySweep => {
                self.rent += self.policy.rho * dead as f64;
                let price = self.live_tail();
                let watermark = self.policy.watermark.min(self.limit / 10 * 9);
                if self.tokens() >= watermark
                    && dead >= self.policy.min_dead_for_pressure.min(self.limit / 8)
                {
                    self.sweep(SweepReason::Pressure, self.policy.recent_steps)
                } else if self.rent >= price as f64 && dead >= self.policy.min_dead_for_rent {
                    self.sweep(SweepReason::Rent, self.policy.recent_steps)
                } else {
                    None
                }
            }
        }
    }

    /// Last resort before the window overflows: fold all but the latest step, including long
    /// arguments of tool calls, such as the text of a new file. Call again if it still does
    /// not fit.
    ///
    /// If that frees nothing, short errors and output exempted by `RESTORE_LIMIT` go as
    /// well. `None` means nothing is left to fold.
    pub fn emergency_sweep(&mut self) -> Option<SweepReport> {
        self.sweep(SweepReason::Emergency, 1).or_else(|| {
            self.force = true;
            let report = self.sweep(SweepReason::Emergency, 1);
            self.force = false;
            report
        })
    }

    /// Tell the context how many estimated tokens really fit, so that a planned sweep
    /// comes before an emergency one.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
    }

    /// The exact text of a tool message, whether or not it has been folded, or of the long
    /// arguments in a message whose calls have.
    pub fn original(&self, turn: i64) -> Option<&str> {
        let e = self.entries.iter().find(|e| e.msg.turn == turn && (e.msg.role == Role::Tool || e.folded))?;
        Some(e.original.as_deref().unwrap_or(&e.msg.content))
    }

    /// Record that the model asked for folded text back. Returns true once the source has
    /// been restored often enough to be exempt from folding.
    pub fn note_restore(&mut self, turn: i64) -> bool {
        let Some(key) = self.entries.iter().find(|e| e.msg.turn == turn).map(|e| key(&e.msg))
        else {
            return false;
        };
        let count = self.restores.entry(key).or_insert(0);
        *count += 1;
        *count >= RESTORE_LIMIT
    }

    fn is_dead(&self, e: &Entry) -> bool {
        self.foldable(e, self.policy.recent_steps)
    }

    fn foldable(&self, e: &Entry, recent: usize) -> bool {
        e.msg.role == Role::Tool
            && !e.folded
            && (self.force || !e.msg.is_error || e.tokens > LONG_ERROR)
            && e.tokens >= self.policy.min_fold_tokens
            && e.step + recent <= self.step
            && (self.force || !self.is_kept(e))
    }

    /// The newest output of a source that was restored often enough. Older ones, such as
    /// earlier runs of a test command, are out of date.
    fn is_kept(&self, e: &Entry) -> bool {
        let source = key(&e.msg);
        self.restores.get(&source).is_some_and(|&n| n >= RESTORE_LIMIT)
            && self.entries.iter().rfind(|x| !x.folded && key(&x.msg) == source).is_some_and(|x| x.msg.turn == e.msg.turn)
    }

    /// Live tokens after the first foldable entry: the text a sweep forces to be re-read.
    fn live_tail(&self) -> usize {
        self.entries
            .iter()
            .skip_while(|e| !self.is_dead(e))
            .filter(|e| !self.is_dead(e))
            .map(|e| e.tokens)
            .sum()
    }

    fn sweep(&mut self, reason: SweepReason, recent: usize) -> Option<SweepReport> {
        let targets: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                self.foldable(e, recent)
                    || reason == SweepReason::Emergency
                        && e.step + recent <= self.step
                        && short_calls(&e.msg, self.policy.min_fold_tokens).is_some()
            })
            .collect();
        self.fold(reason, targets)
    }

    fn fold(&mut self, reason: SweepReason, targets: Vec<usize>) -> Option<SweepReport> {
        let first = *targets.first()?;
        let before = self.tokens();
        let mut folded = Vec::with_capacity(targets.len());
        for i in targets {
            let short = short_calls(&self.entries[i].msg, self.policy.min_fold_tokens);
            let e = &mut self.entries[i];
            if let Some((calls, text)) = short {
                (e.msg.tool_calls, e.original) = (Some(calls), Some(text));
            } else {
                let stub = stub(&e.msg, &e.hash);
                e.original = Some(std::mem::replace(&mut e.msg.content, stub));
            }
            e.tokens = message_tokens(&e.msg);
            e.folded = true;
            folded.push(e.msg.turn);
        }
        self.rent = 0.0;
        Some(SweepReport {
            reason,
            folded,
            tokens_removed: before.saturating_sub(self.tokens()),
            tokens_to_reprocess: self.entries[first..].iter().map(|e| e.tokens).sum(),
        })
    }
}

/// The tool calls of a message with long text arguments replaced by a marker, and the text
/// of those arguments, or `None` if there are none. The arguments stay valid JSON, because
/// chat templates parse them.
fn short_calls(m: &Message, min_tokens: usize) -> Option<(Value, String)> {
    let mut calls = m.tool_calls.clone()?;
    let mut long = Vec::new();
    for args in calls.as_array_mut()?.iter_mut().filter_map(|c| c.pointer_mut("/function/arguments")) {
        // Most servers send the arguments as JSON text, some as an object.
        let mut v = args.as_str().map_or(args.clone(), |s| serde_json::from_str(s).unwrap_or_default());
        let mut cut = false;
        for (name, x) in v.as_object_mut().into_iter().flatten() {
            let Some(s) = x.as_str().filter(|s| estimate_tokens(s) >= min_tokens) else { continue };
            let n = s.chars().count();
            long.push((name.clone(), s.to_owned()));
            *x = json!(format!("[FOLDED turn={0} chars={n} -> call restore_turn({0}) for the exact text]", m.turn));
            cut = true;
        }
        if cut {
            *args = if args.is_string() { json!(v.to_string()) } else { v };
        }
    }
    // Not as JSON, where every quote and line break has a backslash in front.
    let text = match &long[..] {
        [] => return None,
        [(_, s)] => s.clone(),
        _ => long.iter().map(|(name, s)| format!("[{name}]\n{s}")).collect::<Vec<_>>().join("\n"),
    };
    Some((calls, text))
}

/// What a message is about. A call has no tool or target, so its turn stands for it. Text
/// restored from a call has to name that turn as its target.
fn key(m: &Message) -> (String, String) {
    let own = m.tool.is_none().then(|| format!("turn {}", m.turn));
    (m.tool.clone().unwrap_or_default(), m.target.clone().or(own).unwrap_or_default())
}

fn message_tokens(m: &Message) -> usize {
    let calls = m.tool_calls.as_ref().map_or(0, |c| estimate_tokens(&c.to_string()));
    estimate_tokens(&m.content) + calls + 4
}

fn stub(m: &Message, hash: &blake3::Hash) -> String {
    // A command can have several lines, but the marker is one line.
    let target = m.target.as_deref().unwrap_or("-").split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "[FOLDED turn={} tool={} target={target} lines={} sha={} -> call restore_turn({}) for the exact text]",
        m.turn,
        m.tool.as_deref().unwrap_or("-"),
        m.content.lines().count(),
        &hash.to_hex()[..8],
        m.turn
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(ctx: &mut WorkingContext, n: i64, target: &str, body: &str) {
        ctx.push(Message::new(n * 2, Role::Assistant, "reading"));
        let mut m = Message::new(n * 2 + 1, Role::Tool, body);
        m.tool = Some("read_file".into());
        m.target = Some(target.into());
        ctx.push(m);
    }

    fn body(n: i64, tokens: usize) -> String {
        format!("{n:06} ").repeat(tokens / 2)
    }

    fn run(strategy: Strategy, steps: i64, n_ctx: usize) -> (WorkingContext, Vec<SweepReport>) {
        let policy = SweepPolicy { strategy, ..SweepPolicy::for_window(n_ctx) };
        let mut ctx = WorkingContext::new(1000, policy);
        let mut sweeps = Vec::new();
        for n in 0..steps {
            step(&mut ctx, n, &format!("f{n}"), &body(n, 900));
            sweeps.extend(ctx.maybe_sweep());
        }
        (ctx, sweeps)
    }

    #[test]
    fn lazy_sweeps_rarely_and_stays_under_the_watermark() {
        let (lazy, sweeps) = run(Strategy::LazySweep, 50, 65_536);
        let (every, every_sweeps) = run(Strategy::EveryStep, 50, 65_536);
        let (append, none) = run(Strategy::Append, 50, 65_536);
        assert!(none.is_empty());
        assert!(every_sweeps.len() > 40);
        assert!((1..=6).contains(&sweeps.len()), "{} sweeps", sweeps.len());
        assert!(lazy.tokens() < 32_768 && append.tokens() > 40_000);
        assert!(every.tokens() <= lazy.tokens());
    }

    #[test]
    fn prompt_only_changes_when_a_sweep_is_reported() {
        let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
        let mut before: Vec<String> = Vec::new();
        for n in 0..50 {
            step(&mut ctx, n, &format!("f{n}"), &body(n, 900));
            let swept = ctx.maybe_sweep().is_some();
            let now: Vec<String> = ctx.messages().map(|m| m.content.clone()).collect();
            if !swept {
                assert_eq!(now[..before.len()], before[..], "prefix changed at step {n}");
            }
            before = now;
        }
    }

    #[test]
    fn errors_and_recent_output_survive_and_stubs_point_back() {
        let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
        step(&mut ctx, 0, "cd a\ncargo test", &body(0, 900));
        let mut err = Message::new(99, Role::Tool, body(77, 900));
        err.is_error = true;
        ctx.push(err);
        step(&mut ctx, 1, "b", &body(1, 900));
        let report = ctx.emergency_sweep().unwrap();
        assert_eq!(report.folded, [1]);
        let text: Vec<_> = ctx.messages().map(|m| m.content.as_str()).collect();
        assert!(text[1].contains("restore_turn(1)") && text[1].contains("target=cd a cargo test lines="));
        assert!(text[2].starts_with("000077") && text[4].starts_with("000001"));
    }

    #[test]
    fn a_source_restored_twice_is_never_folded_again() {
        let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
        step(&mut ctx, 0, "hot.rs", &body(0, 900));
        step(&mut ctx, 1, "x", &body(1, 900));
        ctx.emergency_sweep().unwrap();
        assert!(!ctx.note_restore(1));
        assert!(ctx.note_restore(1));
        step(&mut ctx, 2, "hot.rs", &body(2, 900));
        step(&mut ctx, 3, "y", &body(3, 900));
        let folded = ctx.emergency_sweep().unwrap().folded;
        assert!(!folded.contains(&5), "{folded:?}");
        assert!(!ctx.note_restore(12345));
    }

    #[test]
    fn exact_repeats_become_pointers_only_while_the_original_is_visible() {
        let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
        step(&mut ctx, 0, "a", &body(0, 900));
        step(&mut ctx, 1, "a", &body(0, 900));
        assert!(ctx.messages().last().unwrap().content.starts_with("[SAME AS turn=1"));
        step(&mut ctx, 2, "b", &body(1, 900));
        ctx.emergency_sweep().unwrap();
        step(&mut ctx, 3, "a", &body(0, 900));
        assert!(ctx.messages().last().unwrap().content.starts_with("000000"));
    }

    #[test]
    fn a_planned_sweep_folds_long_errors_and_keeps_short_ones() {
        let mut ctx = WorkingContext::new(1000, SweepPolicy::for_window(32_768));
        let mut folded = Vec::new();
        for n in 0..8 {
            ctx.push(Message::new(n * 2, Role::Assistant, "testing"));
            let mut m = Message::new(n * 2 + 1, Role::Tool, body(n, if n == 1 { 900 } else { 3400 }));
            m.is_error = true;
            ctx.push(m);
            folded.extend(ctx.maybe_sweep().into_iter().flat_map(|s| s.folded));
        }
        step(&mut ctx, 8, "a", &body(8, 3400));
        folded.extend(ctx.maybe_sweep().unwrap().folded);
        assert_eq!(folded, [1, 5]);
    }

    #[test]
    fn a_folded_call_gives_back_its_long_arguments_as_plain_text() {
        let mut ctx = WorkingContext::new(0, SweepPolicy::for_window(65_536));
        let long = |n| format!("say \"hi\"\n{}", body(n, 900));
        let mut m = Message::new(1, Role::Assistant, "");
        let args = json!({"path": "a.rs", "search": long(1), "replace": long(2)});
        m.tool_calls = Some(json!([{"function": {"name": "edit_file", "arguments": args.to_string()}}]));
        ctx.push(m);
        step(&mut ctx, 1, "a", &body(3, 900));
        assert_eq!(ctx.emergency_sweep().unwrap().folded, [1]);
        let text = ctx.original(1).unwrap();
        for part in [format!("[search]\n{}", long(1)), format!("[replace]\n{}", long(2))] {
            assert!(text.contains(&part), "{text}");
        }
    }

    fn failing(steps: i64, tokens: usize) -> WorkingContext {
        let mut ctx = WorkingContext::new(1000, SweepPolicy::for_window(32_768));
        for n in 0..steps {
            ctx.push(Message::new(n * 2, Role::Assistant, "testing"));
            let mut m = Message::new(n * 2 + 1, Role::Tool, body(n, tokens));
            m.is_error = true;
            ctx.push(m);
            ctx.maybe_sweep();
            while ctx.tokens() > 28_672 && ctx.emergency_sweep().is_some() {}
        }
        ctx
    }

    /// 28,672 is a 32K window minus the default reply size. The agent stops above it.
    #[test]
    fn failed_commands_cannot_fill_the_window() {
        for tokens in [3400, 900, 400] {
            let ctx = failing(90, tokens);
            assert!(ctx.tokens() <= 28_672, "errors of about {tokens} tokens left {}", ctx.tokens());
            assert!(ctx.messages().last().unwrap().content.starts_with("000089"), "the latest error must stay");
        }
        // With room to spare, ordinary errors stay as they are.
        assert!(failing(12, 400).messages().all(|m| !m.content.starts_with("[FOLDED")));
    }
}
