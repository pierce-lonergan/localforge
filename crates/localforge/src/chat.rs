//! Conversations: the context a run works in, and earlier ones from the ledger.

use crate::agent::build_prefix;
use crate::diff;
use crate::event::{Item, ToolItem, ToolState};
use crate::show::safe_line;
use crate::tools;
use anyhow::{Context, Result};
use localforge_memory::context::{Message, Role, SweepPolicy, WorkingContext};
use localforge_memory::estimate_tokens;
use localforge_memory::prefix::Prefix;
use localforge_memory::recall::InContext;
use localforge_memory::store::{Store, Turn};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

/// What the agent says for the model or the user where a chat template needs a message.
/// They are in the ledger, but are not shown as part of a conversation.
pub(crate) const NO_REPLY: &str = "(no reply)";
pub(crate) const WAS_EMPTY: &str = "Your last reply was empty. Call a tool, or say what you did if you are done.";
pub(crate) const WAS_CUT: &str = "Your last reply was cut off by the length limit. Think briefly, then call one tool or give your final answer.";
/// Stands between the user's text and the notes that were found for it.
pub(crate) const NOTES: &str = "\n\n[Notes from earlier sessions]\n";
/// Starts the result of a call that failed.
pub(crate) const ERROR: &str = "ERROR: ";

/// The working context of a chat. It is kept between runs, so that the next message only
/// adds to a prompt that the server still has in its cache.
pub struct Conversation {
    /// Its session in the ledger.
    pub id: String,
    pub(crate) prefix: Prefix,
    pub(crate) ctx: WorkingContext,
    /// Notes the model can already see.
    pub(crate) seen: Vec<InContext>,
    /// To be reported at the next run.
    pub(crate) warnings: Vec<String>,
    /// Real tokens per estimated token, learned from the server's counts.
    pub(crate) scale: f64,
    pub(crate) last_turn: i64,
    /// Items that were reported without a turn in the ledger.
    pub(crate) extra_items: usize,
}

/// An id for a new conversation.
pub fn new_id() -> Result<String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    Ok(format!("{}-{}", now.as_millis(), std::process::id()))
}

impl Conversation {
    /// Start a conversation in the project folder `root`, for a window of `n_ctx` tokens.
    pub fn new(id: impl Into<String>, root: &Path, n_ctx: usize) -> Self {
        let (prefix, warnings) = build_prefix(root);
        Self {
            id: id.into(),
            ctx: WorkingContext::new(prefix.tokens, SweepPolicy::for_window(n_ctx)),
            prefix,
            seen: Vec::new(),
            warnings,
            scale: 1.0,
            last_turn: 0,
            extra_items: 0,
        }
    }

    /// Continue one from the ledger. The model gets its latest messages and answers, in at
    /// most a quarter of the window, and none of the tool output.
    pub fn open(store: &Store, id: &str, root: &Path, n_ctx: usize) -> Result<Self> {
        let mut chat = Self::new(id, root, n_ctx);
        chat.replay(store, n_ctx, n_ctx / 4)?;
        Ok(chat)
    }

    /// Start the context again from the ledger, with at most about `budget` tokens of it.
    pub(crate) fn replay(&mut self, store: &Store, n_ctx: usize, budget: usize) -> Result<()> {
        let turns = store.turns(&self.id)?;
        self.last_turn = turns.last().context("this chat was not found")?.turn_id;
        let all = talk(&turns);
        let (mut kept, mut left) = (Vec::new(), budget);
        for m in all.iter().rev() {
            let mut m = m.clone();
            m.content = tools::shorten(&m.content, budget / 4);
            let Some(rest) = left.checked_sub(estimate_tokens(&m.content) + 4) else { break };
            left = rest;
            kept.push(m);
        }
        // Chat templates want the user to speak first.
        while kept.last().is_some_and(|m| m.role != Role::User) {
            kept.pop();
        }
        let gone = match all.len() - kept.len() {
            0 => String::new(),
            n => format!(" and {n} older messages"),
        };
        if let Some(first) = kept.last_mut() {
            first.content = format!(
                "[This chat was continued later. Its tool output{gone} can no longer be seen, so read a file again before you change it.]\n\n{}",
                first.content
            );
        }
        self.ctx = WorkingContext::new(self.prefix.tokens, SweepPolicy::for_window(n_ctx));
        kept.into_iter().rev().for_each(|m| self.ctx.push(m));
        self.seen.clear();
        Ok(())
    }

    /// Id of the item for a turn in the ledger.
    pub(crate) fn item_id(turn: i64) -> String {
        format!("t{turn}")
    }

    /// Id of an item that is not in the ledger.
    pub(crate) fn extra_id(&mut self) -> String {
        self.extra_items += 1;
        format!("n{}.{}", self.last_turn, self.extra_items)
    }
}

/// What the user said in this turn, without what the agent added.
fn said(t: &Turn) -> Option<&str> {
    let ours = [WAS_EMPTY, WAS_CUT].contains(&t.content.as_str());
    (t.role == "user" && !ours).then(|| t.content.rsplit_once(NOTES).map_or(t.content.as_str(), |(text, _)| text))
}

/// The text and the tool calls of a turn of the model. The calls are JSON on the last line.
fn reply<'a>(t: &'a Turn, next: Option<&Turn>) -> (&'a str, Vec<Value>) {
    let (text, line) = t.content.rsplit_once('\n').unwrap_or_default();
    let calls: Vec<Value> = serde_json::from_str(line).unwrap_or_default();
    if !calls.is_empty() && calls.iter().all(|c| c.get("function").is_some()) {
        return (text, calls);
    }
    // Removing a secret can break the JSON, but there were calls if a result follows.
    if next.is_some_and(|n| n.role == "tool") {
        return (text, vec![]);
    }
    (if t.content == NO_REPLY { "" } else { &t.content }, vec![])
}

/// The user's messages and the model's answers, taking turns. The next one is the user's.
fn talk(turns: &[Turn]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for (i, t) in turns.iter().enumerate() {
        let last = out.last().map(|m| m.role);
        if let Some(text) = said(t) {
            if last == Some(Role::User) {
                out.push(Message::new(0, Role::Assistant, NO_REPLY));
            }
            out.push(Message::new(t.turn_id, Role::User, text));
        } else if t.role == "assistant" {
            let next = turns.get(i + 1);
            let (text, calls) = reply(t, next);
            if !calls.is_empty() || next.is_some_and(|n| n.role == "tool") || text.trim().is_empty() {
                continue;
            }
            // An answer after one that was cut off takes its place.
            if last == Some(Role::Assistant) {
                out.pop();
            }
            out.push(Message::new(t.turn_id, Role::Assistant, text));
        }
    }
    if out.last().is_some_and(|m| m.role == Role::User) {
        out.push(Message::new(0, Role::Assistant, NO_REPLY));
    }
    out
}

/// The name, target and diff of a call for display, from its arguments if they could be read.
pub(crate) fn tool_item(id: String, tool: &str, args: Option<&Value>) -> ToolItem {
    let text = |key: &str| args.and_then(|a| a[key].as_str());
    let diff = match (tool, text("search"), text("replace")) {
        ("edit_file", Some(old), Some(new)) => Some(diff::lines(old, new)),
        _ => None,
    };
    let target = args.and_then(|a| tools::target(tool, a)).unwrap_or_default();
    ToolItem { id, tool: tool.to_owned(), target, state: ToolState::Running, output: String::new(), diff }
}

impl ToolItem {
    /// The item once the call has this result, which is the text that the model gets.
    pub(crate) fn finish(mut self, result: &str, is_error: bool) -> Self {
        let text = if is_error { result.strip_prefix(ERROR).unwrap_or(result) } else { result };
        self.state = match is_error {
            false => ToolState::Done,
            true if text.starts_with("the user declined this") => ToolState::Declined,
            true => ToolState::Failed,
        };
        // Restored text can be longer than any other output.
        self.output = tools::shorten(text, usize::MAX);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub id: String,
    pub title: String,
    /// In milliseconds since 1970.
    pub updated: i64,
}

/// The chats of a project, newest first.
pub fn list(store: &Store) -> Result<Vec<Entry>> {
    let entry = |s: localforge_memory::store::Session| Entry { id: s.id, title: title(&s.first), updated: s.updated * 1000 };
    Ok(store.sessions()?.into_iter().map(entry).collect())
}

/// The title of a chat that starts with this message: its first line.
pub fn title(text: &str) -> String {
    const MAX: usize = 80;
    let text = text.rsplit_once(NOTES).map_or(text, |(text, _)| text);
    let line = safe_line(text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Untitled").trim());
    if line.chars().count() <= MAX { line } else { line.chars().take(MAX - 3).chain("...".chars()).collect() }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shown {
    pub id: String,
    pub title: String,
    pub items: Vec<Item>,
}

/// An earlier chat for display. Secrets are missing here, because the ledger has none.
pub fn load(store: &Store, id: &str) -> Result<Shown> {
    let turns = store.turns(id)?;
    let first = turns.iter().find_map(said).context("this chat was not found")?;
    let mut items = Vec::new();
    let mut calls = Vec::new().into_iter();
    for (i, t) in turns.iter().enumerate() {
        let id = Conversation::item_id(t.turn_id);
        if let Some(text) = said(t) {
            items.push(Item::User { id, text: text.to_owned() });
        } else if t.role == "assistant" {
            let (text, made) = reply(t, turns.get(i + 1));
            if !text.trim().is_empty() {
                items.push(Item::Text { id, text: text.trim().to_owned() });
            }
            calls = made.into_iter();
        } else if t.role == "tool" {
            // The results follow in the order of the calls.
            let call = calls.next().unwrap_or_default();
            let args = &call["function"]["arguments"];
            let args = args.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| args.clone());
            let name = call["function"]["name"].as_str().or(t.tool.as_deref()).unwrap_or_default();
            let mut item = tool_item(id, name, Some(&args));
            if item.target.is_empty() && call.is_null() {
                item.target = t.target.clone().unwrap_or_default();
            }
            items.push(Item::Tool(item.finish(&t.content, t.is_error)));
        }
    }
    Ok(Shown { id: id.to_owned(), title: title(first), items })
}
