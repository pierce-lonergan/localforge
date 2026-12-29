//! What a run reports while it works. As JSON, these are the events and items that the
//! interface of the desktop app knows.

use crate::agent::{Outcome, Totals};
use crate::diff;
use crate::llm::ServerError;
use crate::show::safe;
use crate::stop::Stopped;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Status {
        state: State,
        /// How long the model has been loading.
        #[serde(skip_serializing_if = "Option::is_none")]
        seconds: Option<u64>,
    },
    /// More of the reply that is being written.
    Delta { text: String },
    /// A finished item, or an update of the one with the same id.
    Item { item: Item },
    /// Needs a yes or no, see `approval`.
    Ask { ask: u64, kind: AskKind, path: Option<String>, text: String, length: usize, shortened: bool },
    Answered { ask: u64, allow: bool },
    Usage { prompt: u64, window: u64, cached: u64 },
    Done { totals: Totals },
    Error { text: String, hint: Option<String> },
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    LoadingModel,
    /// The model is reading the prompt.
    Reading,
    Writing,
    Tool,
    /// For the user's answer.
    Waiting,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Command,
    Edit,
}

/// A part of a conversation, as shown to the user.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    User { id: String, text: String },
    Text { id: String, text: String },
    Tool(ToolItem),
    Notice {
        id: String,
        text: String,
        /// Other words for the command line.
        #[serde(skip)]
        line: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolItem {
    pub id: String,
    #[serde(serialize_with = "shown_name")]
    pub tool: String,
    pub target: String,
    pub state: ToolState,
    /// What the model saw, secrets included. It is not stored in this form.
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<Vec<diff::Line>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Running,
    Done,
    Failed,
    /// The user said no.
    Declined,
}

/// The interface calls recalling notes a search.
fn shown_name<S: Serializer>(tool: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(if tool == "memory_recall" { "memory_search" } else { tool })
}

/// Advice in an error that only fits the command line, and what to tell others instead.
const HINTS: &[(&str, &str)] = &[
    ("; try a higher --max-output", "Ask for a smaller step, such as one file at a time."),
    ("; install llama.cpp or pass --server-bin", "Install Ollama or llama.cpp, or choose llama-server in the settings."),
    ("; pass --allow-remote to send your code there", "Your code is only sent to a model server on this computer."),
];

/// What llama-server writes when it cannot start, and what a user can do about it.
const LOGS: &[(&str, &str)] = &[
    ("unable to allocate", MEMORY),
    ("failed to allocate", MEMORY),
    ("unknown model architecture", "This llama-server does not know this kind of model. Update Ollama or llama.cpp, or choose another model."),
    ("invalid argument", "This llama-server does not know a setting that LocalForge needs. Update Ollama or llama.cpp."),
];
const MEMORY: &str = "There is not enough free memory for this model. Close other programs, or choose a smaller model or a smaller context window in the settings.";

/// The end of the server's log is too long for a sentence, so only the line that says most
/// is kept. The first complaint is the cause of the later ones.
fn without_log(text: &str) -> Option<(String, Option<&'static str>)> {
    let (first, log) = text.split_once(crate::server::LOG_TAIL)?;
    let known = LOGS.iter().find_map(|(sign, hint)| Some((log.lines().find(|l| l.contains(sign))?, *hint)));
    let line = known.map(|(line, _)| line).or_else(|| log.lines().rfind(|l| !l.trim().is_empty()));
    let text = line.map_or(first.to_owned(), |l| format!("{first}. It said: {}", crate::show::safe_line(l.trim())));
    Some((text, known.map(|(_, hint)| hint)))
}

impl Event {
    pub fn status(state: State) -> Self {
        Event::Status { state, seconds: None }
    }

    /// The last event of a run. The agent does not send it, so that a program can first get
    /// ready for the next run.
    pub fn ending(result: &anyhow::Result<Outcome>) -> Self {
        let error = match result {
            Ok(out) => return Event::Done { totals: out.totals },
            Err(e) if e.is::<Stopped>() => return Event::Stopped,
            Err(e) => e,
        };
        let mut text = safe(&format!("{error:#}"));
        let mut hint = None;
        if let Some((advice, instead)) = HINTS.iter().find(|(advice, _)| text.contains(advice)) {
            text = text.replace(advice, "");
            hint = Some(*instead);
        } else if let Some((short, advice)) = without_log(&text) {
            (text, hint) = (short, advice);
        } else if text.contains("steps without finishing") {
            hint = Some("Nothing is lost. Write \"go on\" and it continues from here.");
        } else if text.contains("no longer fits") || error.downcast_ref().is_some_and(ServerError::is_too_long) {
            hint = Some("Start a new chat, or choose a larger context window in the settings.");
        }
        Event::Error { text, hint: hint.map(str::to_owned) }
    }

    /// The event as JSON, with the chat it belongs to.
    pub fn for_chat(&self, chat: &str) -> Value {
        let mut v = json!(self);
        v["chat"] = json!(chat);
        v
    }
}

impl Item {
    /// What the command line prints: one short line for a notice or a finished tool call.
    pub fn line(&self) -> Option<String> {
        match self {
            Item::Notice { text, line, .. } => Some(line.as_ref().unwrap_or(text).clone()),
            Item::Tool(t) => match t.state {
                ToolState::Running => None,
                ToolState::Done => Some(format!("{} {}", t.tool, t.target)),
                ToolState::Failed | ToolState::Declined => Some(format!("{} {} (failed)", t.tool, t.target)),
            },
            Item::User { .. } | Item::Text { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn events_have_the_names_of_the_contract() {
        let tool = ToolItem {
            id: "t3".into(), tool: "memory_recall".into(), target: "build".into(), state: ToolState::Declined,
            output: "x".into(), diff: None,
        };
        let edit = ToolItem { tool: "edit_file".into(), diff: Some(diff::lines("a", "b")), ..tool.clone() };
        let totals = Totals { steps: 2, prompt_tokens: 9, cached_tokens: 5, output_tokens: 3, sweeps: 1, seconds: 1.5 };
        for (event, want) in [
            (Event::Status { state: State::LoadingModel, seconds: Some(4) }, json!({"type": "status", "state": "loading_model", "seconds": 4})),
            (Event::status(State::Idle), json!({"type": "status", "state": "idle"})),
            (Event::Delta { text: "a".into() }, json!({"type": "delta", "text": "a"})),
            (Event::Item { item: Item::Tool(tool) }, json!({"type": "item", "item": {"id": "t3", "type": "tool",
                "tool": "memory_search", "target": "build", "state": "declined", "output": "x"}})),
            (Event::Item { item: Item::Tool(edit) }, json!({"type": "item", "item": {"id": "t3", "type": "tool",
                "tool": "edit_file", "target": "build", "state": "declined", "output": "x",
                "diff": [{"kind": "-", "text": "a"}, {"kind": "+", "text": "b"}]}})),
            (Event::Item { item: Item::Notice { id: "n1".into(), text: "b".into(), line: Some("c".into()) } },
                json!({"type": "item", "item": {"id": "n1", "type": "notice", "text": "b"}})),
            (Event::Usage { prompt: 1, window: 2, cached: 3 }, json!({"type": "usage", "prompt": 1, "window": 2, "cached": 3})),
            (Event::Done { totals }, json!({"type": "done", "totals": {"steps": 2, "prompt": 9, "cached": 5, "output": 3, "cleanups": 1, "seconds": 1.5}})),
            (Event::Stopped, json!({"type": "stopped"})),
        ] {
            assert_eq!(json!(event), want);
        }
        assert_eq!(Event::Stopped.for_chat("7"), json!({"type": "stopped", "chat": "7"}));
    }

    #[test]
    fn an_error_is_a_sentence_without_command_line_advice() {
        let ending = |e| match Event::ending(&Err(e)) {
            Event::Error { text, hint } => (text, hint),
            other => panic!("{other:?}"),
        };
        let (text, hint) = ending(anyhow!("llama-server not found; install llama.cpp or pass --server-bin"));
        assert!(text == "llama-server not found" && hint.unwrap().contains("Ollama"));
        let remote = crate::llm::Client::new("http://192.168.1.5:8080", None, false).err().unwrap();
        let (text, hint) = ending(remote);
        assert!(text == "192.168.1.5 is not this machine" && hint.unwrap().contains("this computer"), "{text}");
        let long = ServerError { status: 400, body: "exceed_context_size\u{1b}".into() };
        let (text, hint) = ending(long.into());
        assert!(!text.contains('\u{1b}') && hint.unwrap().contains("new chat"));
        assert!(ending(anyhow!("stopped after 40 steps without finishing")).1.unwrap().contains("go on"));
        let early = |log: &str| ending(anyhow!("llama-server stopped early (exit code: 1){}{log}", crate::server::LOG_TAIL));
        let (text, hint) = early("load: 1\nalloc: unable to allocate CPU buffer\nerror loading model\nexiting\n");
        assert_eq!(text, "llama-server stopped early (exit code: 1). It said: alloc: unable to allocate CPU buffer");
        assert!(hint.unwrap().contains("free memory"));
        assert!(early("error: invalid argument: -fit").1.unwrap().contains("Update"));
        assert_eq!(early("one\ntwo\n\n"), ("llama-server stopped early (exit code: 1). It said: two".into(), None));
        assert_eq!(early("").0, "llama-server stopped early (exit code: 1)");
        assert_eq!(ending(anyhow!("cause").context("what failed")), ("what failed: cause".into(), None));
        assert_eq!(Event::ending(&Err(anyhow!(Stopped).context("loading"))), Event::Stopped);
    }
}
